//! Table d'actions nommées (C39) : l'**unique** endroit du code qui connaît une touche ou un geste.
//!
//! Une touche, un clic, un double clic ou un cran de molette devient une [`Input`] ; la table la traduit en
//! [`ActionId`] ; l'action s'exécute ensuite par un seul chemin (`Model::perform`, module `model`), que le geste
//! vienne du clavier, de la souris ou d'un bouton. La table est une **donnée** (liste de couples entrée et
//! identifiant, avec un contexte) : le réglage par l'utilisateur est hors lot 1, mais rien n'est à refaire pour
//! l'ajouter. Les tests de `tests/table_unique.rs` cherchent les codes de touche hors de ce fichier.

use std::collections::HashMap;
use std::fmt;

use crate::menu::MenuPress;
use crate::shortcuts::ShortcutsPress;

/// Les actions du lecteur. Un identifiant de plus ne se crée qu'ici (liste fermée de C39, plus `FocusBar`,
/// nécessaire à C37 : la barre du plein écran doit être atteignable au clavier).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionId {
    Open,
    PlayPause,
    Back,
    Forward,
    Start,
    End,
    ToggleFullscreen,
    ExitFullscreen,
    Preferences,
    ClosePreferences,
    DismissError,
    FocusBar,
    /// Fenêtre au-dessus des autres, ou non (sous-lot 2.6, C88).
    ToggleAlwaysOnTop,
    /// Entre dans la vue minimale ou en sort (C90).
    ToggleMinimal,
    /// Sort de la vue minimale (Échap, bouton de l'erreur).
    ExitMinimal,
    /// Fichier suivant du dossier (2.4, C81).
    NextFile,
    /// Fichier précédent du dossier (2.4, C81).
    PreviousFile,
    /// Chapitre suivant (Page suivante ou Alt+Droite, #76).
    NextChapter,
    /// Chapitre précédent ou début du chapitre courant (Page précédente ou Alt+Gauche, #76).
    PreviousChapter,
    /// Ouvrir le dossier du fichier dans l'Explorateur, fichier sélectionné (2.4, C83).
    OpenLocation,
    /// Fermer le fichier sans quitter le lecteur (2.4, C84).
    CloseFile,
    /// Vitesse de lecture suivante dans la liste des neuf valeurs (2.11).
    Faster,
    /// Vitesse de lecture précédente (2.11).
    Slower,
    /// Retour à la vitesse normale, 1x (2.11).
    NormalRate,
    /// Sauts de 30 s et de 5 min (sous-lot 2.3, D14 : pas fixes).
    ForwardMedium,
    BackMedium,
    ForwardLong,
    BackLong,
    /// Ouvre ou ferme la boîte « Aller à un temps » (2.3).
    GotoTime,
    CloseGoto,
    /// Bascule du temps de droite : durée ou temps restant (2.3, affichage seulement).
    ToggleRemaining,
    /// Image suivante : avance d'une image puis reste en pause (sous-lot 2.9, C66 à C68).
    StepFrame,
    /// Repère A de la boucle A-B, à la position courante (2.5, C57).
    SetMarkerA,
    /// Repère B de la boucle A-B, à la position courante (2.5, C57, C58).
    SetMarkerB,
    /// Efface les deux repères A-B (2.5 ; touche hors D15, recommandation de la maquette : Ctrl+Retour arrière).
    ClearMarkers,
    /// Boucle du fichier entier (2.5, C59).
    ToggleFileLoop,
    /// Action de fin suivante, en cycle (2.5, C60).
    CycleEndAction,
    /// Ouvre le choix de l'action de fin en ligne sous la barre (2.5, maquette 3d ; touche proposée : Ctrl+Maj+F).
    OpenEndChoice,
    /// Choix de fin ouvert : la sélection va à gauche ou à droite (la rangée est horizontale).
    EndChoiceLeft,
    EndChoiceRight,
    /// Choix de fin ouvert : Entrée applique la sélection et ferme la rangée.
    EndChoiceConfirm,
    /// Choix de fin ouvert : Échap ferme sans changer l'action.
    CloseEndChoice,
    /// Montre ou cache l'indicateur de débit vidéo sur la vidéo (2.16, C74).
    ToggleBitrate,
    /// Volume +5 % : molette vers le haut, flèche Haut, Ctrl+Haut (2.13, D15).
    VolumeUp,
    /// Volume -5 % : molette vers le bas, flèche Bas, Ctrl+Bas (2.13, D15).
    VolumeDown,
    /// Coupe ou rétablit le son : M (2.13, #70).
    ToggleMute,
    /// Ouvre un dossier comme liste de lecture vidéo (S.7 vidéo, D20).
    OpenFolder,
    /// Ouvre ou replie le panneau de la liste de lecture (S.7 vidéo, Ctrl+Maj+P).
    TogglePlaylist,
    /// Active ou désactive le mode aléatoire de la liste de lecture (Ctrl+Maj+S).
    TogglePlaylistShuffle,
    /// Ferme le panneau de la liste de lecture et rend le focus à la fenêtre (Échap).
    ClosePlaylist,
    /// Navigation clavier dans la liste de lecture : ligne précédente, suivante, première, dernière, lire.
    PlaylistUp,
    PlaylistDown,
    PlaylistFirst,
    PlaylistLast,
    PlaylistPlay,
    /// Ouvre ou ferme la liste interactive des chapitres (#76, Ctrl+Maj+C).
    ToggleChapters,
    /// Ferme la liste des chapitres (Échap).
    CloseChapters,
    /// Navigation clavier dans la liste des chapitres.
    ChaptersUp,
    ChaptersDown,
    ChaptersFirst,
    ChaptersLast,
    ChaptersPlay,
    /// Ouvre le menu contextuel : clic droit, touche Menu, Maj+F10 (lot M.0).
    OpenContextMenu,
    /// Piste audio lisible suivante, en cycle (lot M.1) : le moteur choisit, l'interface montre.
    NextAudioTrack,
    /// Décalage audio/vidéo : avancer le son (-pas), retarder (+pas), remettre à 0 ms (lot Son 0.5).
    AudioDelayMinus,
    AudioDelayPlus,
    AudioDelayReset,
    /// Ouvre le sélecteur de fichier audio externe (lot Son 0.5) ; sans vidéo, ne fait rien. Aucune touche par défaut.
    OpenExternalAudio,
    /// Piste de sous-titres suivante, en cycle : Désactivés, puis chaque piste lisible, puis la piste externe (lot ST.11).
    /// Touche : Ctrl+Maj+N.
    NextSubtitleTrack,
    /// Ouvre le sélecteur de fichier de sous-titres (lot T.2b) ; sans vidéo, ne fait rien. Aucune touche par défaut.
    OpenSubtitles,
    /// Ouvre ou ferme l'écran « Raccourcis clavier » : F1, Maj+?, bouton « ? ».
    Shortcuts,
    /// Ferme l'écran « Raccourcis clavier » : Échap, F1.
    CloseShortcuts,
    /// Ouvre ou ferme la fenêtre Égaliseur (lot E3, Ctrl+Maj+E).
    Equalizer,
    /// Ferme la fenêtre Égaliseur (Échap).
    CloseEqualizer,
    /// Réglage de la bande de l'égaliseur qui a le focus : Haut, Bas, Page préc., Page suiv. et Suppr.
    EqualizerBandUp,
    EqualizerBandDown,
    EqualizerBandUpMore,
    EqualizerBandDownMore,
    EqualizerBandZero,
    /// Ouvre la fenêtre Propriétés du fichier (lot T2, Ctrl+P).
    Properties,
    /// Ferme la fenêtre Propriétés (Échap, lot T2).
    CloseProperties,
    /// Fenêtre à 25, 50, 100, 150 ou 200 % de la vidéo : Alt+1 à Alt+5 (lot Z).
    WindowScale25,
    WindowScale50,
    WindowScale100,
    WindowScale150,
    WindowScale200,
    /// Enregistre l'image courante en PNG (Ctrl+S, issue #75).
    CaptureImage,
    /// Copie l'image courante dans le presse-papiers (Ctrl+C hors champ texte, issue #75).
    CopyImage,
    /// Annule l'ecran de choix du dossier de capture (Echap, sans quitter le plein ecran).
    CancelCapturePrompt,
    /// Passe d'un bouton a l'autre de l'ecran de choix du dossier de capture (Tab et Maj+Tab).
    CycleCapturePromptFocus,
}

impl ActionId {
    pub const ALL: [ActionId; 90] = [
        ActionId::Open,
        ActionId::PlayPause,
        ActionId::Back,
        ActionId::Forward,
        ActionId::Start,
        ActionId::End,
        ActionId::ToggleFullscreen,
        ActionId::ExitFullscreen,
        ActionId::Preferences,
        ActionId::ClosePreferences,
        ActionId::DismissError,
        ActionId::FocusBar,
        ActionId::ToggleAlwaysOnTop,
        ActionId::ToggleMinimal,
        ActionId::ExitMinimal,
        ActionId::NextFile,
        ActionId::PreviousFile,
        ActionId::NextChapter,
        ActionId::PreviousChapter,
        ActionId::OpenLocation,
        ActionId::CloseFile,
        ActionId::Faster,
        ActionId::Slower,
        ActionId::NormalRate,
        ActionId::ForwardMedium,
        ActionId::BackMedium,
        ActionId::ForwardLong,
        ActionId::BackLong,
        ActionId::GotoTime,
        ActionId::CloseGoto,
        ActionId::ToggleRemaining,
        ActionId::StepFrame,
        ActionId::SetMarkerA,
        ActionId::SetMarkerB,
        ActionId::ClearMarkers,
        ActionId::ToggleFileLoop,
        ActionId::CycleEndAction,
        ActionId::OpenEndChoice,
        ActionId::EndChoiceLeft,
        ActionId::EndChoiceRight,
        ActionId::EndChoiceConfirm,
        ActionId::CloseEndChoice,
        ActionId::ToggleBitrate,
        ActionId::VolumeUp,
        ActionId::VolumeDown,
        ActionId::ToggleMute,
        ActionId::OpenFolder,
        ActionId::TogglePlaylist,
        ActionId::TogglePlaylistShuffle,
        ActionId::ClosePlaylist,
        ActionId::PlaylistUp,
        ActionId::PlaylistDown,
        ActionId::PlaylistFirst,
        ActionId::PlaylistLast,
        ActionId::PlaylistPlay,
        ActionId::ToggleChapters,
        ActionId::CloseChapters,
        ActionId::ChaptersUp,
        ActionId::ChaptersDown,
        ActionId::ChaptersFirst,
        ActionId::ChaptersLast,
        ActionId::ChaptersPlay,
        ActionId::OpenContextMenu,
        ActionId::NextAudioTrack,
        ActionId::AudioDelayMinus,
        ActionId::AudioDelayPlus,
        ActionId::AudioDelayReset,
        ActionId::OpenExternalAudio,
        ActionId::NextSubtitleTrack,
        ActionId::OpenSubtitles,
        ActionId::Shortcuts,
        ActionId::CloseShortcuts,
        ActionId::Equalizer,
        ActionId::CloseEqualizer,
        ActionId::EqualizerBandUp,
        ActionId::EqualizerBandDown,
        ActionId::EqualizerBandUpMore,
        ActionId::EqualizerBandDownMore,
        ActionId::EqualizerBandZero,
        ActionId::Properties,
        ActionId::CloseProperties,
        ActionId::WindowScale25,
        ActionId::WindowScale50,
        ActionId::WindowScale100,
        ActionId::WindowScale150,
        ActionId::WindowScale200,
        ActionId::CaptureImage,
        ActionId::CopyImage,
        ActionId::CancelCapturePrompt,
        ActionId::CycleCapturePromptFocus,
    ];

    /// Nom stable (celui d'un futur fichier de réglage des raccourcis).
    pub fn name(self) -> &'static str {
        match self {
            ActionId::Open => "open",
            ActionId::PlayPause => "play-pause",
            ActionId::Back => "back",
            ActionId::Forward => "forward",
            ActionId::Start => "start",
            ActionId::End => "end",
            ActionId::ToggleFullscreen => "toggle-fullscreen",
            ActionId::ExitFullscreen => "exit-fullscreen",
            ActionId::Preferences => "preferences",
            ActionId::ClosePreferences => "close-preferences",
            ActionId::DismissError => "dismiss-error",
            ActionId::FocusBar => "focus-bar",
            ActionId::ToggleAlwaysOnTop => "toggle-always-on-top",
            ActionId::ToggleMinimal => "toggle-minimal",
            ActionId::ExitMinimal => "exit-minimal",
            ActionId::NextFile => "next-file",
            ActionId::PreviousFile => "previous-file",
            ActionId::NextChapter => "next-chapter",
            ActionId::PreviousChapter => "previous-chapter",
            ActionId::OpenLocation => "open-location",
            ActionId::CloseFile => "close-file",
            ActionId::Faster => "faster",
            ActionId::Slower => "slower",
            ActionId::NormalRate => "normal-rate",
            ActionId::ForwardMedium => "forward-medium",
            ActionId::BackMedium => "back-medium",
            ActionId::ForwardLong => "forward-long",
            ActionId::BackLong => "back-long",
            ActionId::GotoTime => "goto-time",
            ActionId::CloseGoto => "close-goto",
            ActionId::ToggleRemaining => "toggle-remaining",
            ActionId::StepFrame => "step-frame",
            ActionId::SetMarkerA => "set-marker-a",
            ActionId::SetMarkerB => "set-marker-b",
            ActionId::ClearMarkers => "clear-markers",
            ActionId::ToggleFileLoop => "toggle-file-loop",
            ActionId::CycleEndAction => "cycle-end-action",
            ActionId::OpenEndChoice => "open-end-choice",
            ActionId::EndChoiceLeft => "end-choice-left",
            ActionId::EndChoiceRight => "end-choice-right",
            ActionId::EndChoiceConfirm => "end-choice-confirm",
            ActionId::CloseEndChoice => "close-end-choice",
            ActionId::ToggleBitrate => "toggle-bitrate",
            ActionId::VolumeUp => "volume-up",
            ActionId::VolumeDown => "volume-down",
            ActionId::ToggleMute => "toggle-mute",
            ActionId::OpenFolder => "open-folder",
            ActionId::TogglePlaylist => "toggle-playlist",
            ActionId::TogglePlaylistShuffle => "toggle-playlist-shuffle",
            ActionId::ClosePlaylist => "close-playlist",
            ActionId::PlaylistUp => "playlist-up",
            ActionId::PlaylistDown => "playlist-down",
            ActionId::PlaylistFirst => "playlist-first",
            ActionId::PlaylistLast => "playlist-last",
            ActionId::PlaylistPlay => "playlist-play",
            ActionId::ToggleChapters => "toggle-chapters",
            ActionId::CloseChapters => "close-chapters",
            ActionId::ChaptersUp => "chapters-up",
            ActionId::ChaptersDown => "chapters-down",
            ActionId::ChaptersFirst => "chapters-first",
            ActionId::ChaptersLast => "chapters-last",
            ActionId::ChaptersPlay => "chapters-play",
            ActionId::OpenContextMenu => "context-menu",
            ActionId::Equalizer => "equalizer",
            ActionId::CloseEqualizer => "close-equalizer",
            ActionId::EqualizerBandUp => "eq-band-up",
            ActionId::EqualizerBandDown => "eq-band-down",
            ActionId::EqualizerBandUpMore => "eq-band-up-more",
            ActionId::EqualizerBandDownMore => "eq-band-down-more",
            ActionId::EqualizerBandZero => "eq-band-zero",
            ActionId::NextAudioTrack => "next-audio-track",
            ActionId::AudioDelayMinus => "audio-delay-minus",
            ActionId::AudioDelayPlus => "audio-delay-plus",
            ActionId::AudioDelayReset => "audio-delay-reset",
            ActionId::OpenExternalAudio => "open-external-audio",
            ActionId::NextSubtitleTrack => "next-subtitle-track",
            ActionId::OpenSubtitles => "open-subtitles",
            ActionId::Shortcuts => "shortcuts",
            ActionId::CloseShortcuts => "close-shortcuts",
            ActionId::Properties => "properties",
            ActionId::CloseProperties => "close-properties",
            ActionId::WindowScale25 => "window-scale-quarter",
            ActionId::WindowScale50 => "window-scale-half",
            ActionId::WindowScale100 => "window-scale-original",
            ActionId::WindowScale150 => "window-scale-larger",
            ActionId::WindowScale200 => "window-scale-double",
            ActionId::CaptureImage => "capture-image",
            ActionId::CopyImage => "copy-image",
            ActionId::CancelCapturePrompt => "cancel-capture-prompt",
            ActionId::CycleCapturePromptFocus => "cycle-capture-prompt-focus",
        }
    }

    pub fn from_name(name: &str) -> Option<ActionId> {
        ActionId::ALL.into_iter().find(|id| id.name() == name)
    }
}

/// Touche physique ou logique reconnue par la table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    Enter,
    Escape,
    Tab,
    /// Retour arrière (2.5 : l'effacement des repères A-B, avec Ctrl).
    Backspace,
    /// Suppr (lot E3 : remet à 0 la bande de l'égaliseur qui a le focus).
    Delete,
    /// Touche Menu (applications) du clavier.
    Menu,
    /// Touche de fonction, de 1 à 24.
    F(u8),
    /// Caractère imprimable, en minuscule.
    Char(char),
}

/// Code Windows de la touche Maj, pour lire son état pendant un glissement (un modificateur, pas un raccourci) :
/// la table reste le seul endroit qui nomme des touches.
pub const SHIFT_CODE: i32 = 0x10;
/// Code Windows de la touche Alt, pour suspendre temporairement l'aimantation pendant un déplacement.
pub const ALT_CODE: i32 = 0x12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    pub const NONE: Modifiers = Modifiers { ctrl: false, alt: false, shift: false };
    pub const CTRL: Modifiers = Modifiers { ctrl: true, alt: false, shift: false };
    pub const ALT: Modifiers = Modifiers { ctrl: false, alt: true, shift: false };
}

/// Geste de souris sur la zone vidéo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gesture {
    Click,
    DoubleClick,
    /// Un cran de molette vers l'avant (loin de l'utilisateur).
    WheelForward,
    /// Un cran de molette vers l'arrière.
    WheelBackward,
    /// Un cran de molette horizontale vers la droite (avance, comme Maj+molette sous Windows).
    WheelRight,
    /// Un cran de molette horizontale vers la gauche (recule, comme Maj+molette sous Windows).
    WheelLeft,
    /// Clic du bouton droit (menu contextuel, lot M.0).
    RightClick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Input {
    Key(KeyCode, Modifiers),
    /// Un geste de souris, avec les modificateurs tenus (Ctrl+molette).
    Gesture(Gesture, Modifiers),
}

impl Input {
    pub const fn key(code: KeyCode) -> Input {
        Input::Key(code, Modifiers::NONE)
    }

    /// Un geste sans modificateur.
    pub const fn gesture(gesture: Gesture) -> Input {
        Input::Gesture(gesture, Modifiers::NONE)
    }

    /// Lit « Ctrl+O », « Alt+Enter », « Maj+Left », « F11 », « Click », « Ctrl+WheelForward »... (casse libre ;
    /// « Shift » et « Maj » sont le même modificateur : `parse` relit ce que `Display` écrit). Le séparateur est `+` ;
    /// la virgule et le plus s'écrivent « Comma » et « Plus » pour ne pas être confondus avec la syntaxe.
    pub fn parse(text: &str) -> Option<Input> {
        let mut modifiers = Modifiers::NONE;
        let mut parts = text.split('+').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return match parse_gesture(part) {
                    Some(gesture) => Some(Input::Gesture(gesture, modifiers)),
                    None => parse_key(part).map(|code| Input::Key(code, modifiers)),
                };
            }
            match part.to_ascii_lowercase().as_str() {
                "ctrl" => modifiers.ctrl = true,
                "alt" => modifiers.alt = true,
                "shift" | "maj" => modifiers.shift = true,
                _ => return None,
            }
        }
        None
    }
}

fn parse_gesture(name: &str) -> Option<Gesture> {
    match name.to_ascii_lowercase().as_str() {
        "click" => Some(Gesture::Click),
        "doubleclick" => Some(Gesture::DoubleClick),
        "wheelforward" => Some(Gesture::WheelForward),
        "wheelbackward" => Some(Gesture::WheelBackward),
        "wheelright" => Some(Gesture::WheelRight),
        "wheelleft" => Some(Gesture::WheelLeft),
        "rightclick" => Some(Gesture::RightClick),
        _ => None,
    }
}

fn parse_key(name: &str) -> Option<KeyCode> {
    let lower = name.to_lowercase();
    let code = match lower.as_str() {
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        "space" => KeyCode::Space,
        "enter" => KeyCode::Enter,
        "escape" => KeyCode::Escape,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "menu" => KeyCode::Menu,
        "comma" => KeyCode::Char(','),
        "plus" => KeyCode::Char('+'),
        _ => {
            if let Some(number) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                return (1..=24).contains(&number).then_some(KeyCode::F(number));
            }
            let mut chars = lower.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_alphanumeric() || c.is_ascii_punctuation() => Some(KeyCode::Char(c)),
                _ => None,
            };
        }
    };
    Some(code)
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (modifiers, name) = match self {
            Input::Gesture(gesture, modifiers) => (modifiers, format!("{gesture:?}")),
            Input::Key(code, modifiers) => (modifiers, key_name(*code)),
        };
        for (on, prefix) in [(modifiers.ctrl, "Ctrl"), (modifiers.alt, "Alt"), (modifiers.shift, "Maj")] {
            if on {
                write!(f, "{prefix}+")?;
            }
        }
        f.write_str(&name)
    }
}

/// Le nom que `parse_key` relit : la virgule et le plus ont un nom, les lettres s'écrivent en capitale quand elle
/// tient en un caractère (« ß » reste « ß » : sa capitale s'écrit « SS »).
fn key_name(code: KeyCode) -> String {
    match code {
        KeyCode::F(n) => format!("F{n}"),
        KeyCode::Char(',') => "Comma".to_owned(),
        KeyCode::Char('+') => "Plus".to_owned(),
        KeyCode::Char(c) => {
            let upper: String = c.to_uppercase().collect();
            if upper.chars().count() == 1 { upper } else { c.to_string() }
        }
        other => format!("{other:?}"),
    }
}

/// Quand une liaison s'applique. Une même touche peut ainsi servir deux actions sans ambiguïté (Échap ferme
/// l'erreur affichée, sinon quitte le plein écran).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    Always,
    /// Le panneau « Raccourcis clavier » est ouvert : Échap et F1 le ferment en priorité.
    ShortcutsShown,
    /// Une bande de l'égaliseur a le focus : ses touches passent avant celles de la liste et du volume.
    EqualizerBand,
    /// La fenêtre Égaliseur est ouverte (lot E3) : Échap la ferme.
    EqualizerShown,
    /// La fenêtre Propriétés est ouverte (lot T2) : Échap la ferme.
    PropertiesShown,
    PreferencesShown,
    ErrorShown,
    /// La boîte « Aller à un temps » est ouverte (2.3) : Échap la ferme.
    GotoShown,
    /// Le choix de l'action de fin est ouvert (2.5) : flèches, Entrée et Échap y agissent avant le reste.
    EndChoiceShown,
    /// La liste de lecture a le focus clavier (S.7 vidéo) : Haut, Bas, Début, Fin et Entrée la parcourent.
    PlaylistFocused,
    /// Le panneau de la liste de lecture est ouvert (S.7 vidéo) : Échap le ferme.
    PlaylistShown,
    /// La liste des chapitres a le focus clavier (#76) : Haut, Bas, Début, Fin et Entrée la parcourent.
    ChaptersFocused,
    /// Le panneau des chapitres est ouvert (#76) : Échap le ferme avant le plein écran.
    ChaptersShown,
    /// L'ecran de choix du dossier de capture est ouvert (issue #75) : il est modal, seules ses liaisons agissent.
    CapturePromptShown,
    Fullscreen,
    /// Plein écran, focus clavier **hors** de la barre : Tab y entre (dans la barre, Tab parcourt ses contrôles).
    FullscreenOutsideBar,
    /// Vue minimale : Échap la quitte (après le plein écran, l'erreur et le panneau, plus urgents).
    Minimal,
    /// Aucun menu, liste, champ de saisie ou panneau n'a le focus : ↑ et ↓ règlent le volume.
    NoControlFocus,
}

/// L'état qui sélectionne les liaisons actives. Priorité : panneau des préférences, erreur, plein écran, puis toujours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextState {
    pub shortcuts_shown: bool,
    pub equalizer_shown: bool,
    /// Une bande de la fenêtre Égaliseur a le focus clavier.
    pub equalizer_band_focused: bool,
    pub properties_shown: bool,
    pub preferences_shown: bool,
    pub error_shown: bool,
    pub goto_shown: bool,
    /// Le choix de l'action de fin est ouvert en ligne sous la barre (2.5).
    pub end_choice_shown: bool,
    /// Le panneau de la liste de lecture est ouvert (S.7 vidéo).
    pub playlist_shown: bool,
    /// La liste de lecture a le focus clavier (S.7 vidéo).
    pub playlist_focused: bool,
    /// Le panneau des chapitres est ouvert (#76).
    pub chapters_shown: bool,
    /// La liste des chapitres a le focus clavier (#76).
    pub chapters_focused: bool,
    /// L'ecran de choix du dossier de capture est ouvert (issue #75).
    pub capture_prompt_shown: bool,
    pub fullscreen: bool,
    /// Un contrôle de la barre du plein écran a le focus clavier (C37).
    pub bar_focused: bool,
    /// La vue minimale est active (sous-lot 2.6, C90).
    pub minimal: bool,
    /// Un menu, une liste ou un champ de saisie a le focus clavier : ↑ et ↓ lui appartiennent.
    pub control_focused: bool,
}

impl ContextState {
    fn active(self) -> impl Iterator<Item = Context> {
        // Ecran modal : rien de ce qui est derriere lui ne recoit de touche ni de geste.
        let is_modal = self.capture_prompt_shown;
        [
            self.shortcuts_shown.then_some(Context::ShortcutsShown),
            self.equalizer_band_focused.then_some(Context::EqualizerBand),
            self.equalizer_shown.then_some(Context::EqualizerShown),
            self.properties_shown.then_some(Context::PropertiesShown),
            self.preferences_shown.then_some(Context::PreferencesShown),
            self.error_shown.then_some(Context::ErrorShown),
            self.goto_shown.then_some(Context::GotoShown),
            self.end_choice_shown.then_some(Context::EndChoiceShown),
            (self.playlist_shown && self.playlist_focused).then_some(Context::PlaylistFocused),
            self.playlist_shown.then_some(Context::PlaylistShown),
            self.capture_prompt_shown.then_some(Context::CapturePromptShown),
            (self.chapters_shown && self.chapters_focused).then_some(Context::ChaptersFocused),
            self.chapters_shown.then_some(Context::ChaptersShown),
            (self.fullscreen && !self.bar_focused).then_some(Context::FullscreenOutsideBar),
            self.fullscreen.then_some(Context::Fullscreen),
            self.minimal.then_some(Context::Minimal),
            (!self.control_focused
                && !self.preferences_shown
                && !self.error_shown
                && !self.goto_shown
                && !self.end_choice_shown
                && !self.playlist_focused
                && !self.chapters_focused)
                .then_some(Context::NoControlFocus),
            Some(Context::Always),
        ]
        .into_iter()
        .flatten()
        .filter(move |&context| !is_modal || context == Context::CapturePromptShown)
    }
}

/// Entrées que le système se réserve : refusées à la construction (C39).
const RESERVED: [&str; 3] = ["Alt+F4", "Alt+Tab", "Ctrl+Shift+Escape"];

/// Une ligne de la table.
pub type Entry<'a> = (&'a str, Context, &'a str);

/// Pourquoi une table est refusée. Le message dit laquelle des liaisons est en cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableError {
    UnreadableInput(String),
    UnknownAction(String),
    Reserved(String),
    Duplicate { input: String, context: Context },
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TableError::UnreadableInput(input) => write!(f, "touche ou geste illisible « {input} »"),
            TableError::UnknownAction(name) => write!(f, "action inconnue « {name} »"),
            TableError::Reserved(input) => write!(f, "« {input} » est réservé au système"),
            TableError::Duplicate { input, context } => {
                write!(f, "« {input} » est lié deux fois (contexte {context:?})")
            }
        }
    }
}

impl std::error::Error for TableError {}

/// La table : entrée, contexte, action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionTable {
    bindings: HashMap<(Input, Context), ActionId>,
}

/// Nouveau gain (dB, non borné) de la bande focalisée pour une action de réglage ; `None` pour une autre action.
pub fn equalizer_step(action: ActionId, gain: i32) -> Option<i32> {
    match action {
        ActionId::EqualizerBandUp => Some(gain + 1),
        ActionId::EqualizerBandDown => Some(gain - 1),
        ActionId::EqualizerBandUpMore => Some(gain + 3),
        ActionId::EqualizerBandDownMore => Some(gain - 3),
        ActionId::EqualizerBandZero => Some(0),
        _ => None,
    }
}

/// Liaisons par défaut (seule lettre sans modificateur : M pour muet, #70).
pub const DEFAULT_BINDINGS: [Entry<'static>; 110] = [
    ("Ctrl+O", Context::Always, "open"),
    ("Ctrl+Shift+O", Context::Always, "open-folder"),
    ("Ctrl+S", Context::Always, "capture-image"),
    ("Ctrl+C", Context::NoControlFocus, "copy-image"),
    ("Escape", Context::CapturePromptShown, "cancel-capture-prompt"),
    ("Tab", Context::CapturePromptShown, "cycle-capture-prompt-focus"),
    ("Shift+Tab", Context::CapturePromptShown, "cycle-capture-prompt-focus"),
    ("Ctrl+P", Context::Always, "properties"),
    ("Ctrl+Shift+P", Context::Always, "toggle-playlist"),
    ("Ctrl+Shift+S", Context::Always, "toggle-playlist-shuffle"),
    ("Ctrl+Shift+C", Context::Always, "toggle-chapters"),
    ("Escape", Context::ChaptersShown, "close-chapters"),
    ("Up", Context::ChaptersFocused, "chapters-up"),
    ("Down", Context::ChaptersFocused, "chapters-down"),
    ("Home", Context::ChaptersFocused, "chapters-first"),
    ("End", Context::ChaptersFocused, "chapters-last"),
    ("Enter", Context::ChaptersFocused, "chapters-play"),
    ("RightClick", Context::Always, "context-menu"),
    ("Menu", Context::Always, "context-menu"),
    ("Shift+F10", Context::Always, "context-menu"),
    ("Escape", Context::PlaylistShown, "close-playlist"),
    ("Up", Context::PlaylistFocused, "playlist-up"),
    ("Down", Context::PlaylistFocused, "playlist-down"),
    ("Home", Context::PlaylistFocused, "playlist-first"),
    ("End", Context::PlaylistFocused, "playlist-last"),
    ("Enter", Context::PlaylistFocused, "playlist-play"),
    ("Space", Context::Always, "play-pause"),
    ("Click", Context::Always, "play-pause"),
    ("Left", Context::Always, "back"),
    ("WheelBackward", Context::Always, "volume-down"),
    ("Right", Context::Always, "forward"),
    ("WheelForward", Context::Always, "volume-up"),
    ("Up", Context::NoControlFocus, "volume-up"),
    ("Down", Context::NoControlFocus, "volume-down"),
    ("Maj+WheelBackward", Context::Always, "back"),
    ("Maj+WheelForward", Context::Always, "forward"),
    ("WheelLeft", Context::Always, "back"),
    ("WheelRight", Context::Always, "forward"),
    ("Home", Context::Always, "start"),
    ("End", Context::Always, "end"),
    ("F11", Context::Always, "toggle-fullscreen"),
    ("Alt+Enter", Context::Always, "toggle-fullscreen"),
    ("DoubleClick", Context::Always, "toggle-fullscreen"),
    ("Ctrl+Comma", Context::Always, "preferences"),
    ("Ctrl+PageDown", Context::Always, "next-file"),
    ("Ctrl+PageUp", Context::Always, "previous-file"),
    ("PageDown", Context::Always, "next-chapter"),
    ("PageUp", Context::Always, "previous-chapter"),
    ("Alt+Right", Context::Always, "next-chapter"),
    ("Alt+Left", Context::Always, "previous-chapter"),
    ("Ctrl+E", Context::Always, "open-location"),
    ("Ctrl+W", Context::Always, "close-file"),
    ("Ctrl+Shift+Up", Context::Always, "faster"),
    ("Ctrl+Shift+Down", Context::Always, "slower"),
    ("Ctrl+Shift+Enter", Context::Always, "normal-rate"),
    ("Ctrl+Up", Context::Always, "volume-up"),
    ("Ctrl+Down", Context::Always, "volume-down"),
    ("M", Context::Always, "toggle-mute"),
    ("Shift+Right", Context::Always, "forward-medium"),
    ("Shift+Left", Context::Always, "back-medium"),
    ("Ctrl+Shift+Right", Context::Always, "forward-long"),
    ("Ctrl+Shift+Left", Context::Always, "back-long"),
    ("Ctrl+T", Context::Always, "goto-time"),
    ("Ctrl+Shift+T", Context::Always, "toggle-remaining"),
    ("Ctrl+Right", Context::Always, "step-frame"),
    ("Escape", Context::PropertiesShown, "close-properties"),
    ("Escape", Context::GotoShown, "close-goto"),
    ("Escape", Context::PreferencesShown, "close-preferences"),
    ("Escape", Context::ErrorShown, "dismiss-error"),
    ("Escape", Context::Fullscreen, "exit-fullscreen"),
    ("Ctrl+Shift+A", Context::Always, "toggle-always-on-top"),
    ("Ctrl+Shift+V", Context::Always, "toggle-minimal"),
    ("Escape", Context::Minimal, "exit-minimal"),
    ("Ctrl+B", Context::Always, "set-marker-a"),
    ("Ctrl+Shift+B", Context::Always, "set-marker-b"),
    // Effacement des repères : la maquette écarte Ctrl+Alt (AltGr) et recommande Ctrl+Retour arrière.
    ("Ctrl+Backspace", Context::Always, "clear-markers"),
    ("Ctrl+L", Context::Always, "toggle-file-loop"),
    ("Ctrl+Shift+L", Context::Always, "cycle-end-action"),
    ("Ctrl+Shift+F", Context::Always, "open-end-choice"),
    ("Left", Context::EndChoiceShown, "end-choice-left"),
    ("Right", Context::EndChoiceShown, "end-choice-right"),
    ("Enter", Context::EndChoiceShown, "end-choice-confirm"),
    ("Escape", Context::EndChoiceShown, "close-end-choice"),
    ("Ctrl+Shift+D", Context::Always, "toggle-bitrate"),
    ("Ctrl+Shift+U", Context::Always, "next-audio-track"),
    ("Ctrl+Shift+G", Context::Always, "audio-delay-minus"),
    ("Ctrl+Shift+K", Context::Always, "audio-delay-plus"),
    ("Ctrl+Shift+R", Context::Always, "audio-delay-reset"),
    ("Ctrl+Shift+N", Context::Always, "next-subtitle-track"),
    ("F1", Context::Always, "shortcuts"),
    ("Shift+?", Context::Always, "shortcuts"),
    ("Escape", Context::ShortcutsShown, "close-shortcuts"),
    ("F1", Context::ShortcutsShown, "close-shortcuts"),
    ("Ctrl+Shift+E", Context::Always, "equalizer"),
    ("Escape", Context::EqualizerShown, "close-equalizer"),
    ("Up", Context::EqualizerBand, "eq-band-up"),
    ("Down", Context::EqualizerBand, "eq-band-down"),
    ("PageUp", Context::EqualizerBand, "eq-band-up-more"),
    ("PageDown", Context::EqualizerBand, "eq-band-down-more"),
    ("Delete", Context::EqualizerBand, "eq-band-zero"),
    // Lot Z : le chiffre, ou le caractère que la même touche produit sans Maj sur un clavier AZERTY.
    ("Alt+1", Context::Always, "window-scale-quarter"),
    ("Alt+&", Context::Always, "window-scale-quarter"),
    ("Alt+2", Context::Always, "window-scale-half"),
    ("Alt+é", Context::Always, "window-scale-half"),
    ("Alt+3", Context::Always, "window-scale-original"),
    ("Alt+\"", Context::Always, "window-scale-original"),
    ("Alt+4", Context::Always, "window-scale-larger"),
    ("Alt+'", Context::Always, "window-scale-larger"),
    ("Alt+5", Context::Always, "window-scale-double"),
    ("Alt+(", Context::Always, "window-scale-double"),
];

/// Liaisons de macOS (maquette M.7). « Ctrl » y est la touche ⌘ : Slint la livre ainsi. Le plein
/// écran, ⌃⌘F, n'est que dans la barre des menus ([`MacShortcut::of`]).
pub const MACOS_BINDINGS: [Entry<'static>; 81] = [
    ("Ctrl+O", Context::Always, "open"),
    ("Ctrl+Shift+O", Context::Always, "open-folder"),
    ("Ctrl+S", Context::Always, "capture-image"),
    ("Ctrl+C", Context::NoControlFocus, "copy-image"),
    ("Ctrl+Alt+Right", Context::Always, "next-file"),
    ("Ctrl+Alt+Left", Context::Always, "previous-file"),
    ("Ctrl+I", Context::Always, "properties"),
    ("Ctrl+E", Context::Always, "open-location"),
    ("Ctrl+W", Context::Always, "close-file"),
    ("Space", Context::Always, "play-pause"),
    ("Click", Context::Always, "play-pause"),
    ("Left", Context::Always, "back"),
    ("Right", Context::Always, "forward"),
    ("WheelLeft", Context::Always, "back"),
    ("WheelRight", Context::Always, "forward"),
    ("Shift+Left", Context::Always, "back-medium"),
    ("Shift+Right", Context::Always, "forward-medium"),
    ("Ctrl+Shift+Left", Context::Always, "back-long"),
    ("Ctrl+Shift+Right", Context::Always, "forward-long"),
    ("Ctrl+Right", Context::Always, "step-frame"),
    ("Home", Context::Always, "start"),
    ("End", Context::Always, "end"),
    ("Alt+Right", Context::Always, "next-chapter"),
    ("Alt+Left", Context::Always, "previous-chapter"),
    ("Ctrl+T", Context::Always, "goto-time"),
    ("Ctrl+Shift+Up", Context::Always, "faster"),
    ("Ctrl+Shift+Down", Context::Always, "slower"),
    ("Ctrl+Shift+Enter", Context::Always, "normal-rate"),
    ("Ctrl+B", Context::Always, "set-marker-a"),
    ("Ctrl+Shift+B", Context::Always, "set-marker-b"),
    ("Ctrl+Alt+B", Context::Always, "clear-markers"),
    ("Up", Context::NoControlFocus, "volume-up"),
    ("Down", Context::NoControlFocus, "volume-down"),
    ("WheelForward", Context::Always, "volume-up"),
    ("WheelBackward", Context::Always, "volume-down"),
    ("M", Context::Always, "toggle-mute"),
    ("Ctrl+Shift+U", Context::Always, "next-audio-track"),
    ("Ctrl+Shift+G", Context::Always, "audio-delay-minus"),
    ("Ctrl+Shift+K", Context::Always, "audio-delay-plus"),
    ("Ctrl+Shift+R", Context::Always, "audio-delay-reset"),
    ("Ctrl+L", Context::Always, "toggle-file-loop"),
    ("Ctrl+Shift+L", Context::Always, "cycle-end-action"),
    ("Ctrl+Shift+F", Context::Always, "open-end-choice"),
    ("DoubleClick", Context::Always, "toggle-fullscreen"),
    ("Ctrl+Shift+V", Context::Always, "toggle-minimal"),
    ("Ctrl+Shift+P", Context::Always, "toggle-playlist"),
    ("Ctrl+Shift+S", Context::Always, "toggle-playlist-shuffle"),
    ("Ctrl+Shift+C", Context::Always, "toggle-chapters"),
    ("Escape", Context::ChaptersShown, "close-chapters"),
    ("Up", Context::ChaptersFocused, "chapters-up"),
    ("Down", Context::ChaptersFocused, "chapters-down"),
    ("Home", Context::ChaptersFocused, "chapters-first"),
    ("End", Context::ChaptersFocused, "chapters-last"),
    ("Enter", Context::ChaptersFocused, "chapters-play"),
    ("Ctrl+Shift+T", Context::Always, "toggle-remaining"),
    ("Ctrl+Shift+D", Context::Always, "toggle-bitrate"),
    ("Ctrl+Shift+A", Context::Always, "toggle-always-on-top"),
    ("Ctrl+Comma", Context::Always, "preferences"),
    ("Shift+?", Context::Always, "shortcuts"),
    ("RightClick", Context::Always, "context-menu"),
    ("Up", Context::PlaylistFocused, "playlist-up"),
    ("Down", Context::PlaylistFocused, "playlist-down"),
    ("Home", Context::PlaylistFocused, "playlist-first"),
    ("End", Context::PlaylistFocused, "playlist-last"),
    ("Enter", Context::PlaylistFocused, "playlist-play"),
    ("Left", Context::EndChoiceShown, "end-choice-left"),
    ("Right", Context::EndChoiceShown, "end-choice-right"),
    ("Enter", Context::EndChoiceShown, "end-choice-confirm"),
    ("Escape", Context::CapturePromptShown, "cancel-capture-prompt"),
    ("Tab", Context::CapturePromptShown, "cycle-capture-prompt-focus"),
    ("Shift+Tab", Context::CapturePromptShown, "cycle-capture-prompt-focus"),
    ("Escape", Context::EndChoiceShown, "close-end-choice"),
    ("Escape", Context::ShortcutsShown, "close-shortcuts"),
    ("Escape", Context::PropertiesShown, "close-properties"),
    ("Escape", Context::PreferencesShown, "close-preferences"),
    ("Escape", Context::ErrorShown, "dismiss-error"),
    ("Escape", Context::GotoShown, "close-goto"),
    ("Escape", Context::PlaylistShown, "close-playlist"),
    ("Escape", Context::Fullscreen, "exit-fullscreen"),
    ("Escape", Context::Minimal, "exit-minimal"),
    ("Tab", Context::FullscreenOutsideBar, "focus-bar"),
];

/// Liaison propre au plein écran : Tab entre dans la barre de commandes (C37, atteignable au clavier).
pub const FULLSCREEN_BINDINGS: [Entry<'static>; 1] = [("Tab", Context::FullscreenOutsideBar, "focus-bar")];

impl ActionTable {
    /// Construit la table ; refuse une entrée illisible, un identifiant inconnu, une touche réservée au système
    /// et une liaison en double (même entrée, même contexte).
    pub fn new(entries: &[Entry<'_>]) -> Result<ActionTable, TableError> {
        let reserved: Vec<Input> = RESERVED.iter().filter_map(|text| Input::parse(text)).collect();
        let mut bindings = HashMap::new();
        for (text, context, name) in entries {
            let input = Input::parse(text).ok_or_else(|| TableError::UnreadableInput((*text).to_owned()))?;
            let action = ActionId::from_name(name).ok_or_else(|| TableError::UnknownAction((*name).to_owned()))?;
            if reserved.contains(&input) {
                return Err(TableError::Reserved(input.to_string()));
            }
            if bindings.insert((input, *context), action).is_some() {
                return Err(TableError::Duplicate { input: input.to_string(), context: *context });
            }
        }
        Ok(ActionTable { bindings })
    }

    /// La table livrée.
    pub fn standard() -> Result<ActionTable, TableError> {
        let all: Vec<Entry<'static>> = DEFAULT_BINDINGS.iter().chain(FULLSCREEN_BINDINGS.iter()).copied().collect();
        ActionTable::new(&all)
    }

    /// La table de la version macOS.
    pub fn macos() -> Result<ActionTable, TableError> {
        ActionTable::new(&MACOS_BINDINGS)
    }

    /// L'action liée à `input` dans l'état `state`, la liaison du contexte le plus prioritaire d'abord. Une entrée
    /// non liée ne donne rien : rien ne se passe.
    pub fn resolve(&self, input: Input, state: ContextState) -> Option<ActionId> {
        state.active().find_map(|context| self.bindings.get(&(input, context)).copied())
    }

    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Les touches liées à une action (texte lisible, pour les infobulles et la documentation).
    pub fn inputs_of(&self, action: ActionId) -> Vec<Input> {
        let mut inputs: Vec<Input> =
            self.bindings.iter().filter(|(_, bound)| **bound == action).map(|((input, _), _)| *input).collect();
        inputs.sort_by_key(ToString::to_string);
        inputs.dedup();
        inputs
    }
}

// --- Les touches écrites et reconnues à la façon de macOS ----------------------------------------------------------

/// Une touche de la barre des menus : le caractère qu'AppKit attend et ses modificateurs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MacShortcut {
    code: KeyCode,
    pub control: bool,
    pub option: bool,
    pub shift: bool,
    pub command: bool,
}

impl MacShortcut {
    const fn command(c: char) -> MacShortcut {
        MacShortcut { code: KeyCode::Char(c), control: false, option: false, shift: false, command: true }
    }

    /// Commandes du système, hors de la table : elles n'agissent pas sur la lecture.
    pub const QUIT: MacShortcut = MacShortcut::command('q');
    pub const HIDE: MacShortcut = MacShortcut::command('h');
    pub const HIDE_OTHERS: MacShortcut = MacShortcut { option: true, ..MacShortcut::command('h') };
    pub const MINIMIZE: MacShortcut = MacShortcut::command('m');
    /// La table ne connaît pas ⌃ : Slint ne le transmet pas à part.
    const FULLSCREEN: MacShortcut = MacShortcut { control: true, ..MacShortcut::command('f') };

    fn from_input(input: Input) -> Option<MacShortcut> {
        let Input::Key(code, Modifiers { ctrl, alt, shift }) = input else { return None };
        Some(MacShortcut { code, control: false, option: alt, shift, command: ctrl })
    }

    /// La touche qui déclenche `action` depuis tout écran, ou rien.
    pub fn of(table: &ActionTable, action: ActionId) -> Option<MacShortcut> {
        if action == ActionId::ToggleFullscreen {
            return Some(MacShortcut::FULLSCREEN);
        }
        // ↑ et ↓ règlent le volume, sauf dans un champ ou une liste : leur ligne de menu les montre quand même.
        let is_general = |context| matches!(context, Context::Always | Context::NoControlFocus);
        let bound = table.bindings.iter().filter(|((_, context), bound)| is_general(*context) && **bound == action);
        bound.filter_map(|((input, _), _)| MacShortcut::from_input(*input)).min_by_key(ToString::to_string)
    }

    /// L'équivalent clavier d'un `NSMenuItem` : un caractère, tel que la touche l'écrit. AppKit ne reconnaît ⇧⌘B que par
    /// « B » : « b » accompagné de Maj ne répond jamais.
    pub fn equivalent(self) -> char {
        match self.code {
            KeyCode::Char(c) if self.shift => c.to_ascii_uppercase(),
            KeyCode::Char(c) => c,
            KeyCode::Space => ' ',
            KeyCode::Enter => '\r',
            KeyCode::Escape => '\u{1b}',
            KeyCode::Tab => '\t',
            KeyCode::Backspace => '\u{8}',
            KeyCode::Delete => '\u{f728}',
            KeyCode::Up => '\u{f700}',
            KeyCode::Down => '\u{f701}',
            KeyCode::Left => '\u{f702}',
            KeyCode::Right => '\u{f703}',
            KeyCode::Home => '\u{f729}',
            KeyCode::End => '\u{f72b}',
            KeyCode::PageUp => '\u{f72c}',
            KeyCode::PageDown => '\u{f72d}',
            KeyCode::Menu => '\u{f735}',
            KeyCode::F(number) => char::from_u32(0xf703 + u32::from(number)).unwrap_or(' '),
        }
    }

    /// Vrai si [`MacShortcut::equivalent`] dit déjà Maj (« B », « ? ») : ce n'est alors plus un modificateur du menu.
    pub fn is_shift_implied(self) -> bool {
        self.shift && matches!(self.code, KeyCode::Char(_))
    }

    /// Vrai si la touche s'écrit avec Maj (« ? ») : Maj n'est alors pas un modificateur à montrer.
    fn is_shifted_symbol(self) -> bool {
        self.shift && matches!(self.code, KeyCode::Char(c) if c.is_ascii_punctuation())
    }
}

/// « ⇧⌘O », « ⌥← », « ? »... : l'ordre et les signes des menus de macOS.
impl fmt::Display for MacShortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shift = self.shift && !self.is_shifted_symbol();
        for (on, sign) in [(self.control, "⌃"), (self.option, "⌥"), (shift, "⇧"), (self.command, "⌘")] {
            if on {
                f.write_str(sign)?;
            }
        }
        f.write_str(match self.code {
            KeyCode::Left => "←",
            KeyCode::Right => "→",
            KeyCode::Up => "↑",
            KeyCode::Down => "↓",
            KeyCode::Home => "↖",
            KeyCode::End => "↘",
            KeyCode::PageUp => "⇞",
            KeyCode::PageDown => "⇟",
            KeyCode::Enter => "↩",
            KeyCode::Escape => "⎋",
            KeyCode::Tab => "⇥",
            KeyCode::Backspace => "⌫",
            KeyCode::Delete => "⌦",
            KeyCode::Space => "␣",
            KeyCode::Char(c) => return write!(f, "{}", c.to_uppercase()),
            KeyCode::Menu | KeyCode::F(_) => return f.write_str(&key_name(self.code)),
        })
    }
}

// --- Le clavier du menu contextuel (lot M.0) : les touches ne sont connues que d'ici ----------------------------

impl MenuPress {
    /// Réduit une touche de la table à ce que le menu comprend. Les touches qui l'ouvrent (Menu, Maj+F10) le ferment ;
    /// tout le reste est sans effet, sans jamais agir sur le lecteur derrière (le menu a le clavier).
    pub fn from_input(input: Input) -> MenuPress {
        match input {
            Input::Key(KeyCode::Up, Modifiers::NONE) => MenuPress::Up,
            Input::Key(KeyCode::Down, Modifiers::NONE) => MenuPress::Down,
            Input::Key(KeyCode::Left, Modifiers::NONE) => MenuPress::Left,
            Input::Key(KeyCode::Right, Modifiers::NONE) => MenuPress::Right,
            Input::Key(KeyCode::Home, Modifiers::NONE) => MenuPress::First,
            Input::Key(KeyCode::End, Modifiers::NONE) => MenuPress::Last,
            Input::Key(KeyCode::Enter | KeyCode::Space, Modifiers::NONE) => MenuPress::Activate,
            Input::Key(KeyCode::Escape | KeyCode::Menu, Modifiers::NONE) => MenuPress::Close,
            Input::Key(KeyCode::F(10), Modifiers { ctrl: false, alt: false, shift: true }) => MenuPress::Close,
            _ => MenuPress::Other,
        }
    }
}

impl ShortcutsPress {
    /// Réduit une touche de la fenêtre des raccourcis : Échap ou F1 ferment le panneau.
    pub fn from_input(input: Input) -> ShortcutsPress {
        match input {
            Input::Key(KeyCode::Escape | KeyCode::F(1), Modifiers::NONE) => ShortcutsPress::Close,
            _ => ShortcutsPress::Other,
        }
    }
}

/// Échap seul : ce qui ferme « À propos » depuis la fenêtre du lecteur (lot A1).
pub fn is_plain_escape(input: Input) -> bool {
    input == Input::Key(KeyCode::Escape, Modifiers::NONE)
}

// --- Du texte de Slint vers une entrée -----------------------------------------------------------------------

/// Convertit l'événement de touche de Slint (texte et modificateurs) en [`Input`]. `None` : touche sans effet
/// pour la table (modificateur seul, caractère de contrôle inconnu).
pub fn input_from_slint(text: &str, modifiers: Modifiers) -> Option<Input> {
    use slint::platform::Key;
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    // Une touche de modification tenue a aussi son texte, un caractère de contrôle que la suite lirait comme Ctrl+lettre
    // (Ctrl puis Maj ouvrirait la liste de lecture). Les lettres, elles, arrivent telles quelles.
    let modifier_keys = [
        Key::Shift,
        Key::ShiftR,
        Key::Control,
        Key::ControlR,
        Key::Alt,
        Key::AltGr,
        Key::CapsLock,
        Key::Meta,
        Key::MetaR,
    ];
    if modifier_keys.iter().any(|key| char::from(*key) == c) {
        return None;
    }
    // Ctrl+H arrive de Windows comme U+0008, le caractère de Key::Backspace : il est donc lu comme
    // Ctrl+Retour arrière (efface les repères A-B), conséquence acceptée de la touche recommandée par la maquette.
    let special = [
        (Key::LeftArrow, KeyCode::Left),
        (Key::RightArrow, KeyCode::Right),
        (Key::UpArrow, KeyCode::Up),
        (Key::DownArrow, KeyCode::Down),
        (Key::Home, KeyCode::Home),
        (Key::End, KeyCode::End),
        (Key::PageUp, KeyCode::PageUp),
        (Key::PageDown, KeyCode::PageDown),
        (Key::Space, KeyCode::Space),
        (Key::Return, KeyCode::Enter),
        (Key::Escape, KeyCode::Escape),
        (Key::Tab, KeyCode::Tab),
        (Key::Backtab, KeyCode::Tab),
        (Key::Backspace, KeyCode::Backspace),
        (Key::Delete, KeyCode::Delete),
        (Key::Menu, KeyCode::Menu),
    ];
    if let Some((key, code)) = special.iter().find(|(key, _)| char::from(*key) == c) {
        // Maj+Tab arrive sous son propre caractere : il reste Tab avec Maj.
        let shift = modifiers.shift || char::from(*key) == char::from(Key::Backtab);
        return Some(Input::Key(*code, Modifiers { shift, ..modifiers }));
    }
    let function =
        [Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12];
    if let Some(index) = function.iter().position(|key| char::from(*key) == c) {
        let number = u8::try_from(index + 1).ok()?;
        return Some(Input::Key(KeyCode::F(number), modifiers));
    }
    // Avec Ctrl, Windows peut livrer le caractère de contrôle (Ctrl+O donne U+000F) : on le ramène à la lettre.
    if modifiers.ctrl && ('\u{1}'..='\u{1a}').contains(&c) {
        let letter = char::from(b'a' + u8::try_from(u32::from(c) - 1).ok()?);
        return Some(Input::Key(KeyCode::Char(letter), modifiers));
    }
    if c.is_alphanumeric() || c.is_ascii_punctuation() {
        return Some(Input::Key(KeyCode::Char(c.to_lowercase().next().unwrap_or(c)), modifiers));
    }
    None
}

/// Entrée des touches sous macOS : la même lecture que partout, les touches de modification y étant déjà écartées.
pub fn input_from_slint_on_macos(text: &str, modifiers: Modifiers) -> Option<Input> {
    input_from_slint(text, modifiers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(error_shown: bool, fullscreen: bool) -> ContextState {
        ContextState { preferences_shown: false, error_shown, fullscreen, ..ContextState::default() }
    }

    fn table() -> ActionTable {
        ActionTable::standard().expect("la table livrée est valide")
    }

    #[test]
    fn given_the_standard_table_when_built_then_it_is_valid_and_only_m_is_a_single_letter_binding() {
        let table = table();
        assert_eq!(table.len(), DEFAULT_BINDINGS.len() + FULLSCREEN_BINDINGS.len());
        for entry in DEFAULT_BINDINGS.iter().chain(FULLSCREEN_BINDINGS.iter()) {
            let Some(Input::Key(KeyCode::Char(c), modifiers)) = Input::parse(entry.0) else { continue };
            assert!(modifiers != Modifiers::NONE || c == 'm', "lettre seule liée hors M : {}", entry.0);
        }
    }

    /// Actions sans touche propre, atteignables au clavier par le menu contextuel (Menu ou Maj+F10, flèches, Entrée) :
    /// « Ouvrir un fichier de sous-titres... » (lot T.2b). Le choix de leur touche appartient à l'utilisateur.
    const MENU_ONLY: [ActionId; 2] = [ActionId::OpenSubtitles, ActionId::OpenExternalAudio];

    #[test]
    fn la_table_de_macos_suit_la_maquette() {
        let table = ActionTable::macos().expect("la table de macOS est valide");
        assert_eq!(table.len(), MACOS_BINDINGS.len());
        // Le tableau de la maquette M.7, touche de macOS comprise.
        let mockup = [
            (ActionId::Preferences, "⌘,"),
            (ActionId::Open, "⌘O"),
            (ActionId::OpenFolder, "⇧⌘O"),
            (ActionId::NextFile, "⌥⌘→"),
            (ActionId::PreviousFile, "⌥⌘←"),
            (ActionId::Properties, "⌘I"),
            (ActionId::OpenLocation, "⌘E"),
            (ActionId::CloseFile, "⌘W"),
            (ActionId::PlayPause, "␣"),
            (ActionId::Back, "←"),
            (ActionId::Forward, "→"),
            (ActionId::BackMedium, "⇧←"),
            (ActionId::ForwardMedium, "⇧→"),
            (ActionId::BackLong, "⇧⌘←"),
            (ActionId::ForwardLong, "⇧⌘→"),
            (ActionId::StepFrame, "⌘→"),
            (ActionId::Start, "↖"),
            (ActionId::End, "↘"),
            (ActionId::NextChapter, "⌥→"),
            (ActionId::PreviousChapter, "⌥←"),
            (ActionId::GotoTime, "⌘T"),
            (ActionId::Faster, "⇧⌘↑"),
            (ActionId::Slower, "⇧⌘↓"),
            (ActionId::NormalRate, "⇧⌘↩"),
            (ActionId::SetMarkerA, "⌘B"),
            (ActionId::SetMarkerB, "⇧⌘B"),
            (ActionId::ClearMarkers, "⌥⌘B"),
            (ActionId::ToggleFileLoop, "⌘L"),
            (ActionId::CycleEndAction, "⇧⌘L"),
            (ActionId::OpenEndChoice, "⇧⌘F"),
            (ActionId::VolumeUp, "↑"),
            (ActionId::VolumeDown, "↓"),
            (ActionId::ToggleMute, "M"),
            (ActionId::NextAudioTrack, "⇧⌘U"),
            (ActionId::ToggleFullscreen, "⌃⌘F"),
            (ActionId::ToggleMinimal, "⇧⌘V"),
            (ActionId::TogglePlaylist, "⇧⌘P"),
            (ActionId::TogglePlaylistShuffle, "⇧⌘S"),
            (ActionId::ToggleRemaining, "⇧⌘T"),
            (ActionId::ToggleBitrate, "⇧⌘D"),
            (ActionId::ToggleAlwaysOnTop, "⇧⌘A"),
            (ActionId::Shortcuts, "?"),
        ];
        for (action, key) in mockup {
            assert_eq!(MacShortcut::of(&table, action).map(|key| key.to_string()).as_deref(), Some(key), "{action:?}");
        }
    }

    #[test]
    fn echap_annule_la_capture_sans_quitter_le_plein_ecran_sur_windows_et_macos() {
        let escape = Input::parse("Escape").expect("touche Escape");
        let in_fullscreen_prompt =
            ContextState { capture_prompt_shown: true, fullscreen: true, ..ContextState::default() };
        let in_windowed_prompt = ContextState { capture_prompt_shown: true, ..ContextState::default() };

        for (label, table) in [
            ("Windows (DEFAULT_BINDINGS)", ActionTable::standard().expect("table Windows valide")),
            ("macOS (MACOS_BINDINGS)", ActionTable::macos().expect("table macOS valide")),
        ] {
            assert_eq!(
                table.resolve(escape, in_fullscreen_prompt),
                Some(ActionId::CancelCapturePrompt),
                "{label} : Echap pendant l'ecran de choix en plein ecran doit annuler la capture, pas quitter le plein ecran"
            );
            assert_eq!(
                table.resolve(escape, in_windowed_prompt),
                Some(ActionId::CancelCapturePrompt),
                "{label} : Echap pendant l'ecran de choix en fenetre doit annuler la capture"
            );
        }
    }

    #[test]
    fn tenir_les_modificateurs_ne_declenche_rien_sur_macos() {
        let ctrl_shift = Modifiers { ctrl: true, shift: true, alt: false };
        for code in 0x10..=0x18 {
            let text = char::from(code).to_string();
            if text != "\u{13}" {
                assert_eq!(input_from_slint_on_macos(&text, ctrl_shift), None, "{code:#x}");
            }
        }
        let playlist = Input::Key(KeyCode::Char('p'), ctrl_shift);
        assert_eq!(input_from_slint_on_macos("P", ctrl_shift), Some(playlist));
    }

    #[test]
    fn une_touche_de_menu_a_l_equivalent_qu_appkit_attend() {
        let table = ActionTable::macos().unwrap();
        let equivalent = |action| MacShortcut::of(&table, action).unwrap().equivalent();
        assert_eq!(equivalent(ActionId::Open), 'o');
        assert_eq!(equivalent(ActionId::OpenFolder), 'O');
        assert_eq!(equivalent(ActionId::Shortcuts), '?');
        assert_eq!(equivalent(ActionId::NextChapter), '\u{f703}');
        assert_eq!(equivalent(ActionId::NormalRate), '\r');
        assert_eq!([MacShortcut::QUIT, MacShortcut::HIDE_OTHERS].map(|key| key.to_string()), ["⌘Q", "⌥⌘H"]);
    }

    #[test]
    fn given_every_action_of_the_lot_when_the_table_is_read_then_each_has_an_input() {
        let table = table();
        for action in ActionId::ALL {
            if MENU_ONLY.contains(&action) {
                continue;
            }
            assert!(!table.inputs_of(action).is_empty(), "{} n'a aucune entrée", action.name());
        }
    }

    #[test]
    fn given_keys_and_gestures_when_resolved_then_the_table_alone_translates_them() {
        let table = table();
        let none = state(false, false);
        let key = |code, modifiers| Input::Key(code, modifiers);
        assert_eq!(table.resolve(key(KeyCode::Char('o'), Modifiers::CTRL), none), Some(ActionId::Open));
        assert_eq!(table.resolve(key(KeyCode::Space, Modifiers::NONE), none), Some(ActionId::PlayPause));
        assert_eq!(table.resolve(Input::gesture(Gesture::Click), none), Some(ActionId::PlayPause));
        assert_eq!(table.resolve(key(KeyCode::Left, Modifiers::NONE), none), Some(ActionId::Back));
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelBackward), none), Some(ActionId::VolumeDown));
        assert_eq!(table.resolve(key(KeyCode::Right, Modifiers::NONE), none), Some(ActionId::Forward));
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelForward), none), Some(ActionId::VolumeUp));
        assert_eq!(table.resolve(key(KeyCode::Home, Modifiers::NONE), none), Some(ActionId::Start));
        assert_eq!(table.resolve(key(KeyCode::End, Modifiers::NONE), none), Some(ActionId::End));
        assert_eq!(table.resolve(key(KeyCode::F(11), Modifiers::NONE), none), Some(ActionId::ToggleFullscreen));
        assert_eq!(table.resolve(key(KeyCode::Enter, Modifiers::ALT), none), Some(ActionId::ToggleFullscreen));
        assert_eq!(table.resolve(Input::gesture(Gesture::DoubleClick), none), Some(ActionId::ToggleFullscreen));
        assert_eq!(table.resolve(key(KeyCode::Char(','), Modifiers::CTRL), none), Some(ActionId::Preferences));
        assert_eq!(table.resolve(key(KeyCode::Char('p'), Modifiers::CTRL), none), Some(ActionId::Properties));
        assert_eq!(
            table.resolve(key(KeyCode::Char('p'), Modifiers { ctrl: true, alt: false, shift: true }), none),
            Some(ActionId::TogglePlaylist)
        );
        let props_open = ContextState { properties_shown: true, ..ContextState::default() };
        assert_eq!(table.resolve(key(KeyCode::Escape, Modifiers::NONE), props_open), Some(ActionId::CloseProperties));
    }

    #[test]
    fn given_the_speed_keys_when_resolved_then_ctrl_shift_up_down_and_enter_drive_the_speed_and_nothing_else() {
        let table = table();
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        let expected = [
            (KeyCode::Up, ActionId::Faster),
            (KeyCode::Down, ActionId::Slower),
            (KeyCode::Enter, ActionId::NormalRate),
        ];
        for (code, action) in expected {
            for state in [state(false, false), state(true, false), state(false, true)] {
                assert_eq!(table.resolve(Input::Key(code, ctrl_shift), state), Some(action), "{code:?}");
            }
            // Les mêmes touches sans Ctrl, ou sans Maj, ne changent pas la vitesse (flèches : volume ou position).
            let shift = Modifiers { ctrl: false, alt: false, shift: true };
            for modifiers in [Modifiers::NONE, Modifiers::CTRL, shift, Modifiers::ALT] {
                assert_ne!(table.resolve(Input::Key(code, modifiers), state(false, false)), Some(action), "{code:?}");
            }
            assert_eq!(table.inputs_of(action), [Input::Key(code, ctrl_shift)], "une seule entrée pour {action:?}");
        }
    }

    #[test]
    fn given_the_speed_keys_when_compared_to_every_other_binding_then_none_shares_them() {
        for text in ["Ctrl+Shift+Up", "Ctrl+Shift+Down", "Ctrl+Shift+Enter"] {
            let input = Input::parse(text).expect(text);
            let holders: Vec<_> = DEFAULT_BINDINGS
                .iter()
                .chain(FULLSCREEN_BINDINGS.iter())
                .filter(|entry| Input::parse(entry.0) == Some(input))
                .map(|entry| entry.2)
                .collect();
            assert_eq!(holders.len(), 1, "{text} est lié plusieurs fois : {holders:?}");
        }
    }

    #[test]
    fn given_the_slint_arrow_and_return_keys_with_ctrl_and_shift_when_converted_then_they_reach_the_speed_actions() {
        let table = table();
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        for (key, action) in [
            (slint::platform::Key::UpArrow, ActionId::Faster),
            (slint::platform::Key::DownArrow, ActionId::Slower),
            (slint::platform::Key::Return, ActionId::NormalRate),
        ] {
            let input = input_from_slint(&char::from(key).to_string(), ctrl_shift).expect("touche lue");
            assert_eq!(table.resolve(input, state(false, false)), Some(action), "{key:?}");
        }
    }

    #[test]
    fn given_escape_when_the_context_changes_then_the_most_urgent_action_wins() {
        let table = table();
        let escape = Input::key(KeyCode::Escape);
        assert_eq!(table.resolve(escape, state(false, false)), None);
        assert_eq!(table.resolve(escape, state(false, true)), Some(ActionId::ExitFullscreen));
        assert_eq!(table.resolve(escape, state(true, false)), Some(ActionId::DismissError));
        assert_eq!(table.resolve(escape, state(true, true)), Some(ActionId::DismissError));
    }

    #[test]
    fn given_the_preferences_panel_when_escape_is_pressed_then_it_closes_the_panel_before_anything_else() {
        let table = table();
        let escape = Input::key(KeyCode::Escape);
        for (error_shown, fullscreen) in [(false, false), (true, false), (false, true), (true, true)] {
            let shown = ContextState { preferences_shown: true, error_shown, fullscreen, ..ContextState::default() };
            assert_eq!(table.resolve(escape, shown), Some(ActionId::ClosePreferences));
        }
        assert_eq!(table.resolve(escape, state(false, false)), None, "hors panneau, Échap ne ferme rien");
    }

    #[test]
    fn given_the_window_keys_of_d15_when_resolved_then_always_on_top_and_the_minimal_view_are_bound() {
        let table = table();
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        let none = state(false, false);
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('a'), ctrl_shift), none), Some(ActionId::ToggleAlwaysOnTop));
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('v'), ctrl_shift), none), Some(ActionId::ToggleMinimal));
    }

    #[test]
    fn given_the_minimal_view_when_escape_is_pressed_then_it_leaves_the_view_after_everything_more_urgent() {
        let table = table();
        let escape = Input::key(KeyCode::Escape);
        let minimal = ContextState { minimal: true, ..ContextState::default() };
        assert_eq!(table.resolve(escape, minimal), Some(ActionId::ExitMinimal));
        assert_eq!(table.resolve(escape, ContextState { error_shown: true, ..minimal }), Some(ActionId::DismissError));
        assert_eq!(table.resolve(escape, ContextState { fullscreen: true, ..minimal }), Some(ActionId::ExitFullscreen));
        assert_eq!(
            table.resolve(escape, ContextState { preferences_shown: true, ..minimal }),
            Some(ActionId::ClosePreferences)
        );
    }

    #[test]
    fn given_tab_when_in_fullscreen_then_it_enters_the_bar_and_otherwise_is_left_to_the_toolkit() {
        let table = table();
        let tab = Input::key(KeyCode::Tab);
        assert_eq!(table.resolve(tab, state(false, true)), Some(ActionId::FocusBar));
        assert_eq!(table.resolve(tab, state(false, false)), None);
    }

    #[test]
    fn given_the_focus_inside_the_bar_when_tab_is_pressed_then_the_table_leaves_it_to_the_toolkit() {
        // Sinon Tab ramènerait toujours au premier contrôle et les autres seraient hors d'atteinte (C21).
        let table = table();
        let in_bar = ContextState { fullscreen: true, bar_focused: true, ..ContextState::default() };
        assert_eq!(table.resolve(Input::key(KeyCode::Tab), in_bar), None);
        assert_eq!(table.resolve(Input::key(KeyCode::Escape), in_bar), Some(ActionId::ExitFullscreen));
    }

    #[test]
    fn given_every_action_when_the_table_is_read_then_each_has_a_keyboard_binding() {
        // C21 : toutes les fonctions du lot sont atteignables sans souris.
        let table = ActionTable::standard().unwrap();
        for action in ActionId::ALL {
            if MENU_ONLY.contains(&action) {
                continue;
            }
            let inputs = table.inputs_of(action);
            assert!(inputs.iter().any(|input| matches!(input, Input::Key(..))), "{action:?} n'a aucune touche");
        }
    }

    #[test]
    fn given_an_unbound_key_or_gesture_when_resolved_then_nothing_happens() {
        let table = table();
        let none = state(false, false);
        for text in ["A", "F", "D", "Ctrl+Q", "Ctrl+Left", "F5", "Shift+Up"] {
            let input = Input::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(table.resolve(input, none), None, "{text}");
        }
    }

    #[test]
    fn given_plain_up_and_down_when_resolved_then_volume_moves_without_touching_speed_shortcuts() {
        use slint::platform::Key;
        let table = table();
        let none = state(false, false);
        for (text, action) in [
            ("Up", ActionId::VolumeUp),
            ("Down", ActionId::VolumeDown),
            ("Ctrl+Up", ActionId::VolumeUp),
            ("Ctrl+Down", ActionId::VolumeDown),
            ("Ctrl+Shift+Up", ActionId::Faster),
            ("Ctrl+Shift+Down", ActionId::Slower),
        ] {
            let input = Input::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(table.resolve(input, none), Some(action), "{text}");
        }
        for (key, action) in [(Key::UpArrow, ActionId::VolumeUp), (Key::DownArrow, ActionId::VolumeDown)] {
            let input = input_from_slint(&char::from(key).to_string(), Modifiers::NONE).expect("touche lue");
            assert_eq!(table.resolve(input, none), Some(action), "{key:?}");
            let input = input_from_slint(&char::from(key).to_string(), Modifiers::CTRL).expect("touche lue");
            assert_eq!(table.resolve(input, none), Some(action), "Ctrl+{key:?}");
        }
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        for (key, action) in [(Key::UpArrow, ActionId::Faster), (Key::DownArrow, ActionId::Slower)] {
            let input = input_from_slint(&char::from(key).to_string(), ctrl_shift).expect("touche lue");
            assert_eq!(table.resolve(input, none), Some(action), "Ctrl+Maj+{key:?}");
        }
        for text in ["Shift+Up", "Shift+Down", "Alt+Up", "Alt+Down"] {
            let input = Input::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(table.resolve(input, none), None, "{text}");
        }
    }

    #[test]
    fn given_menu_list_or_field_focus_when_plain_up_or_down_then_volume_is_left_to_the_control() {
        let table = table();
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        for (label, context) in [
            ("contrôle", ContextState { control_focused: true, ..ContextState::default() }),
            ("préférences", ContextState { preferences_shown: true, ..ContextState::default() }),
            ("aller à un temps", ContextState { goto_shown: true, ..ContextState::default() }),
            ("choix de fin", ContextState { end_choice_shown: true, ..ContextState::default() }),
            ("erreur", ContextState { error_shown: true, ..ContextState::default() }),
        ] {
            for (key, name) in [(KeyCode::Up, "Up"), (KeyCode::Down, "Down")] {
                assert_eq!(table.resolve(Input::Key(key, Modifiers::NONE), context), None, "{label} {name}");
                assert_eq!(
                    table.resolve(Input::Key(key, Modifiers::CTRL), context),
                    Some(if key == KeyCode::Up { ActionId::VolumeUp } else { ActionId::VolumeDown }),
                    "{label} Ctrl+{name}"
                );
                assert_eq!(
                    table.resolve(Input::Key(key, ctrl_shift), context),
                    Some(if key == KeyCode::Up { ActionId::Faster } else { ActionId::Slower }),
                    "{label} Ctrl+Maj+{name}"
                );
            }
        }
    }

    #[test]
    fn given_a_duplicate_binding_when_built_then_the_table_is_refused_with_a_message() {
        let error = ActionTable::new(&[("Space", Context::Always, "play-pause"), ("space", Context::Always, "open")])
            .unwrap_err();
        assert!(matches!(error, TableError::Duplicate { .. }));
        assert!(error.to_string().contains("lié deux fois"), "{error}");
        // Même entrée dans deux contextes différents : permis.
        assert!(
            ActionTable::new(&[
                ("Escape", Context::ErrorShown, "dismiss-error"),
                ("Escape", Context::Fullscreen, "exit-fullscreen")
            ])
            .is_ok()
        );
    }

    #[test]
    fn given_an_unknown_action_when_built_then_the_table_is_refused_with_a_message() {
        let error = ActionTable::new(&[("Space", Context::Always, "lancer-les-missiles")]).unwrap_err();
        assert_eq!(error, TableError::UnknownAction("lancer-les-missiles".into()));
        assert!(error.to_string().contains("action inconnue"), "{error}");
    }

    #[test]
    fn given_a_key_reserved_by_the_system_when_built_then_the_table_is_refused() {
        for text in ["Alt+F4", "alt+f4", "Alt+Tab", "Ctrl+Shift+Escape"] {
            let error = ActionTable::new(&[(text, Context::Always, "open")]).unwrap_err();
            assert!(matches!(error, TableError::Reserved(_)), "{text} : {error}");
            assert!(error.to_string().contains("réservé au système"), "{error}");
        }
    }

    #[test]
    fn given_an_unreadable_input_when_built_then_the_table_is_refused() {
        for text in ["", "Ctrl+", "+O", "Ctrl+Ctrl", "Hyper+O", "F25", "F0", "OO", "Ctrl+O+P"] {
            assert!(
                matches!(ActionTable::new(&[(text, Context::Always, "open")]), Err(TableError::UnreadableInput(_))),
                "{text:?}"
            );
        }
    }

    #[test]
    fn given_the_names_of_the_actions_when_round_tripped_then_they_are_stable_and_distinct() {
        for action in ActionId::ALL {
            assert_eq!(ActionId::from_name(action.name()), Some(action));
        }
        let mut names: Vec<_> = ActionId::ALL.iter().map(|a| a.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ActionId::ALL.len());
        assert_eq!(ActionId::from_name("Open"), None);
    }

    #[test]
    fn given_slint_key_texts_when_converted_then_the_inputs_match() {
        use slint::platform::Key;
        let none = Modifiers::NONE;
        let text = |key: Key| char::from(key).to_string();
        assert_eq!(input_from_slint(&text(Key::LeftArrow), none), Some(Input::key(KeyCode::Left)));
        assert_eq!(input_from_slint(&text(Key::RightArrow), none), Some(Input::key(KeyCode::Right)));
        assert_eq!(input_from_slint(&text(Key::Home), none), Some(Input::key(KeyCode::Home)));
        assert_eq!(input_from_slint(&text(Key::End), none), Some(Input::key(KeyCode::End)));
        assert_eq!(input_from_slint(&text(Key::Space), none), Some(Input::key(KeyCode::Space)));
        assert_eq!(input_from_slint(&text(Key::Escape), none), Some(Input::key(KeyCode::Escape)));
        assert_eq!(
            input_from_slint(&text(Key::Return), Modifiers::ALT),
            Some(Input::Key(KeyCode::Enter, Modifiers::ALT))
        );
        assert_eq!(input_from_slint(&text(Key::F11), none), Some(Input::key(KeyCode::F(11))));
        assert_eq!(input_from_slint("o", Modifiers::CTRL), Some(Input::Key(KeyCode::Char('o'), Modifiers::CTRL)));
        assert_eq!(input_from_slint("O", Modifiers::CTRL), Some(Input::Key(KeyCode::Char('o'), Modifiers::CTRL)));
        // Ctrl+O livré comme caractère de contrôle.
        assert_eq!(input_from_slint("\u{f}", Modifiers::CTRL), Some(Input::Key(KeyCode::Char('o'), Modifiers::CTRL)));
        assert_eq!(input_from_slint(",", Modifiers::CTRL), Some(Input::Key(KeyCode::Char(','), Modifiers::CTRL)));
        // Modificateur seul, texte vide, plusieurs caractères : sans effet.
        assert_eq!(input_from_slint(&text(Key::Control), none), None);
        assert_eq!(input_from_slint("", none), None);
        assert_eq!(input_from_slint("ab", none), None);
    }

    // --- Socle du lot 2 (sous-lot 2.0) : C76 ---------------------------------------------------------------------

    const ALL_MODIFIERS: [Modifiers; 8] = [
        Modifiers::NONE,
        Modifiers::CTRL,
        Modifiers::ALT,
        Modifiers { ctrl: false, alt: false, shift: true },
        Modifiers { ctrl: true, alt: true, shift: false },
        Modifiers { ctrl: true, alt: false, shift: true },
        Modifiers { ctrl: false, alt: true, shift: true },
        Modifiers { ctrl: true, alt: true, shift: true },
    ];

    /// Toutes les touches que `input_from_slint` ou la table peuvent produire : nommées, F1 à F24, lettres, chiffres,
    /// ponctuation (dont les deux caractères qui se confondraient avec la syntaxe) et une lettre à majuscule double.
    fn every_key() -> Vec<KeyCode> {
        let named = [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Space,
            KeyCode::Enter,
            KeyCode::Escape,
            KeyCode::Tab,
            KeyCode::Menu,
        ];
        let functions = (1..=24).map(KeyCode::F);
        let chars = ('a'..='z').chain('0'..='9').chain(",+-.<>/;'[]=`\\ß".chars()).map(KeyCode::Char);
        named.into_iter().chain(functions).chain(chars).collect()
    }

    fn every_gesture() -> [Gesture; 7] {
        [
            Gesture::Click,
            Gesture::DoubleClick,
            Gesture::WheelForward,
            Gesture::WheelBackward,
            Gesture::WheelRight,
            Gesture::WheelLeft,
            Gesture::RightClick,
        ]
    }

    #[test]
    fn given_any_key_or_gesture_with_any_modifiers_when_displayed_then_parse_reads_back_the_same_input() {
        for modifiers in ALL_MODIFIERS {
            for code in every_key() {
                let input = Input::Key(code, modifiers);
                assert_eq!(Input::parse(&input.to_string()), Some(input), "{input} ({input:?})");
            }
            for gesture in every_gesture() {
                let input = Input::Gesture(gesture, modifiers);
                assert_eq!(Input::parse(&input.to_string()), Some(input), "{input} ({input:?})");
            }
        }
    }

    #[test]
    fn given_every_binding_of_the_standard_table_when_displayed_then_parse_reads_it_back() {
        for (text, ..) in DEFAULT_BINDINGS.iter().chain(FULLSCREEN_BINDINGS.iter()) {
            let input = Input::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(Input::parse(&input.to_string()), Some(input), "{text}");
        }
    }

    #[test]
    fn given_maj_or_shift_when_parsed_then_both_spellings_give_the_same_modifier() {
        let shifted = Modifiers { ctrl: false, alt: false, shift: true };
        let expected = Some(Input::Key(KeyCode::Left, shifted));
        assert_eq!(Input::parse("Shift+Left"), expected);
        assert_eq!(Input::parse("Maj+Left"), expected);
        assert_eq!(Input::parse("maj+left"), expected);
        assert_eq!(Input::Key(KeyCode::Left, shifted).to_string(), "Maj+Left");
    }

    #[test]
    fn given_the_page_keys_when_parsed_displayed_or_received_from_slint_then_they_are_known() {
        use slint::platform::Key;
        assert_eq!(Input::parse("PageUp"), Some(Input::key(KeyCode::PageUp)));
        assert_eq!(Input::parse("ctrl+pagedown"), Some(Input::Key(KeyCode::PageDown, Modifiers::CTRL)));
        assert_eq!(Input::Key(KeyCode::PageDown, Modifiers::CTRL).to_string(), "Ctrl+PageDown");
        assert_eq!(
            input_from_slint(&char::from(Key::PageUp).to_string(), Modifiers::NONE),
            Some(Input::key(KeyCode::PageUp))
        );
        assert_eq!(
            input_from_slint(&char::from(Key::PageDown).to_string(), Modifiers::CTRL),
            Some(Input::Key(KeyCode::PageDown, Modifiers::CTRL))
        );
    }

    #[test]
    fn given_a_modified_gesture_when_resolved_then_it_is_distinct_from_the_plain_gesture() {
        let table = ActionTable::new(&[
            ("WheelForward", Context::Always, "forward"),
            ("Ctrl+WheelForward", Context::Always, "end"),
            ("Maj+Click", Context::Always, "start"),
        ])
        .expect("table valide");
        let none = state(false, false);
        let wheel = |modifiers| Input::Gesture(Gesture::WheelForward, modifiers);
        assert_eq!(table.resolve(wheel(Modifiers::NONE), none), Some(ActionId::Forward));
        assert_eq!(table.resolve(wheel(Modifiers::CTRL), none), Some(ActionId::End));
        assert_eq!(table.resolve(wheel(Modifiers::ALT), none), None);
        let shift_click = Input::Gesture(Gesture::Click, Modifiers { ctrl: false, alt: false, shift: true });
        assert_eq!(table.resolve(shift_click, none), Some(ActionId::Start));
        assert_eq!(table.resolve(Input::gesture(Gesture::Click), none), None);
    }

    #[test]
    fn given_the_wheel_when_resolved_then_plain_moves_volume_and_shift_or_horizontal_seeks_5_seconds() {
        let table = table();
        let none = state(false, false);
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelForward), none), Some(ActionId::VolumeUp));
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelBackward), none), Some(ActionId::VolumeDown));
        assert_eq!(table.resolve(Input::Gesture(Gesture::WheelForward, shift), none), Some(ActionId::Forward));
        assert_eq!(table.resolve(Input::Gesture(Gesture::WheelBackward, shift), none), Some(ActionId::Back));
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelRight), none), Some(ActionId::Forward));
        assert_eq!(table.resolve(Input::gesture(Gesture::WheelLeft), none), Some(ActionId::Back));
        assert_eq!(table.resolve(Input::Key(KeyCode::Up, Modifiers::CTRL), none), Some(ActionId::VolumeUp));
        assert_eq!(table.resolve(Input::Key(KeyCode::Down, Modifiers::CTRL), none), Some(ActionId::VolumeDown));
    }

    #[test]
    fn given_the_mute_key_when_resolved_then_m_toggles_mute_with_a_stable_name() {
        let table = table();
        let none = state(false, false);
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('m'), Modifiers::NONE), none), Some(ActionId::ToggleMute));
        assert_eq!(
            input_from_slint("m", Modifiers::NONE).and_then(|input| table.resolve(input, none)),
            Some(ActionId::ToggleMute)
        );
        assert_eq!(
            input_from_slint("M", Modifiers::NONE).and_then(|input| table.resolve(input, none)),
            Some(ActionId::ToggleMute)
        );
        assert_eq!(ActionId::ToggleMute.name(), "toggle-mute");
        assert_eq!(ActionId::from_name("toggle-mute"), Some(ActionId::ToggleMute));
    }

    #[test]
    fn given_a_misplaced_or_unknown_part_in_a_gesture_when_parsed_then_it_is_refused() {
        for text in ["WheelForward+Ctrl", "Ctrl+Hyper+Click", "Ctrl+Click+Click", "Ctrl+", "Ctrl+Wheel"] {
            assert_eq!(Input::parse(text), None, "{text:?}");
        }
        let duplicate = ActionTable::new(&[
            ("Ctrl+WheelForward", Context::Always, "forward"),
            ("ctrl+wheelforward", Context::Always, "end"),
        ]);
        assert!(matches!(duplicate, Err(TableError::Duplicate { .. })));
    }

    #[test]
    fn given_the_reserved_keys_in_any_spelling_when_built_then_the_table_is_refused() {
        for text in ["Ctrl+Maj+Escape", "Ctrl+Shift+Escape", "Alt+F4", "Alt+Tab"] {
            let error = ActionTable::new(&[(text, Context::Always, "open")]).unwrap_err();
            assert!(matches!(error, TableError::Reserved(_)), "{text} : {error}");
        }
    }

    /// Les touches proposées par la décision D15 (`docs/LOT-2.md`), écrites avec les noms de la table.
    const D15_KEYS: [&str; 22] = [
        "Shift+Right",
        "Shift+Left",
        "Ctrl+Shift+Right",
        "Ctrl+Shift+Left",
        "Ctrl+T",
        "Ctrl+Shift+T",
        "Ctrl+Right",
        "Ctrl+PageDown",
        "Ctrl+PageUp",
        "Ctrl+E",
        "Ctrl+W",
        "Ctrl+B",
        "Ctrl+Shift+B",
        "Ctrl+L",
        "Ctrl+Shift+L",
        "Ctrl+Up",
        "Ctrl+Down",
        "F8",
        "Ctrl+Shift+Up",
        "Ctrl+Shift+Down",
        "Ctrl+Shift+Enter",
        "Ctrl+Shift+D",
    ];

    #[test]
    fn given_the_keys_proposed_by_d15_when_added_to_the_standard_table_then_the_table_stays_valid() {
        let all: Vec<Entry<'static>> = DEFAULT_BINDINGS
            .iter()
            .chain(FULLSCREEN_BINDINGS.iter())
            .copied()
            .chain(
                // Les touches D15 déjà liées par un sous-lot livré ne se comptent pas deux fois.
                D15_KEYS
                    .iter()
                    .filter(|text| !DEFAULT_BINDINGS.iter().any(|bound| Input::parse(bound.0) == Input::parse(text)))
                    .map(|text| (*text, Context::Always, "open")),
            )
            .collect();
        let table = ActionTable::new(&all).expect("D15 ne doit ni doubler une touche ni prendre une touche réservée");
        assert_eq!(table.len(), all.len());
    }

    #[test]
    fn given_the_keys_windows_confuses_with_tab_enter_and_backspace_when_binding_then_none_uses_them() {
        // Ctrl+I, Ctrl+J, Ctrl+M et Ctrl+H arrivent comme Tab, Entrée et Retour arrière : D15 les évite, avec ou sans Maj.
        let confusable = ['i', 'j', 'm', 'h'];
        for text in DEFAULT_BINDINGS.iter().chain(FULLSCREEN_BINDINGS.iter()).map(|entry| entry.0).chain(D15_KEYS) {
            let Some(Input::Key(KeyCode::Char(c), modifiers)) = Input::parse(text) else { continue };
            assert!(!(modifiers.ctrl && confusable.contains(&c)), "{text} se confond avec une touche de contrôle");
        }
    }

    /// Les textes que Slint livre pour les touches tenues, sous Windows comme sous macOS.
    fn pressed(texts: &[(&str, Modifiers)]) -> Vec<ActionId> {
        let table = table();
        let actions = |&(text, modifiers)| {
            input_from_slint(text, modifiers).and_then(|input| table.resolve(input, ContextState::default()))
        };
        texts.iter().filter_map(actions).collect()
    }

    #[test]
    fn given_ctrl_held_when_another_modifier_is_pressed_then_nothing_happens() {
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        for code in 0x10..=0x18_u8 {
            let text = char::from(code).to_string();
            for modifiers in [Modifiers::NONE, Modifiers::CTRL, ctrl_shift] {
                assert_eq!(input_from_slint(&text, modifiers), None, "{code:#x} {modifiers:?}");
            }
        }
    }

    #[test]
    fn given_ctrl_then_shift_or_shift_then_ctrl_when_a_letter_is_typed_then_only_its_action_runs_once() {
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        let both = Modifiers { ctrl: true, alt: false, shift: true };
        for (letter, action) in [("P", ActionId::TogglePlaylist), ("N", ActionId::NextSubtitleTrack)] {
            let ctrl_first = [("\u{11}", Modifiers::CTRL), ("\u{10}", both), (letter, both)];
            let shift_first = [("\u{10}", shift), ("\u{11}", both), (letter, both)];
            assert_eq!(pressed(&ctrl_first), [action], "Ctrl puis Maj puis {letter}");
            assert_eq!(pressed(&shift_first), [action], "Maj puis Ctrl puis {letter}");
        }
        assert_eq!(input_from_slint("P", both), Some(Input::Key(KeyCode::Char('p'), both)));
    }

    #[test]
    fn given_ctrl_shift_letters_when_received_from_slint_then_the_letter_and_both_modifiers_are_kept() {
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        let expected = Some(Input::Key(KeyCode::Char('t'), ctrl_shift));
        assert_eq!(input_from_slint("T", ctrl_shift), expected);
        assert_eq!(input_from_slint("t", ctrl_shift), expected);
        // La limite connue : Ctrl+Maj+I arrive comme Tab et se lit comme Tab (voir la table : jamais liée).
        assert_eq!(input_from_slint("\t", ctrl_shift), Some(Input::Key(KeyCode::Tab, ctrl_shift)));
    }

    // --- Sous-lot 2.4 : fichier suivant et précédent, emplacement, fermer ---------------------------------------------

    #[test]
    fn given_the_file_actions_when_the_table_is_read_then_each_has_the_d15_key_and_a_stable_name() {
        let table = table();
        let none = state(false, false);
        let ctrl = |code| Input::Key(code, Modifiers::CTRL);
        assert_eq!(table.resolve(ctrl(KeyCode::PageDown), none), Some(ActionId::NextFile));
        assert_eq!(table.resolve(ctrl(KeyCode::PageUp), none), Some(ActionId::PreviousFile));
        assert_eq!(table.resolve(ctrl(KeyCode::Char('e')), none), Some(ActionId::OpenLocation));
        assert_eq!(table.resolve(ctrl(KeyCode::Char('w')), none), Some(ActionId::CloseFile));
        for (action, name) in [
            (ActionId::NextFile, "next-file"),
            (ActionId::PreviousFile, "previous-file"),
            (ActionId::OpenLocation, "open-location"),
            (ActionId::CloseFile, "close-file"),
        ] {
            assert_eq!(action.name(), name);
            assert_eq!(ActionId::from_name(name), Some(action));
        }
    }

    #[test]
    fn given_the_file_keys_when_pressed_without_ctrl_then_chapter_or_unbound() {
        let table = table();
        for text in ["E", "W", "Shift+PageDown"] {
            let input = Input::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(table.resolve(input, state(false, false)), None, "{text}");
        }
        assert_eq!(table.resolve(Input::parse("PageDown").unwrap(), state(false, false)), Some(ActionId::NextChapter));
        assert_eq!(
            table.resolve(Input::parse("PageUp").unwrap(), state(false, false)),
            Some(ActionId::PreviousChapter)
        );
    }

    #[test]
    fn given_the_action_names_when_read_then_each_is_a_stable_lowercase_kebab_case_word() {
        for action in ActionId::ALL {
            let name = action.name();
            let well_formed = !name.is_empty()
                && !name.starts_with('-')
                && !name.ends_with('-')
                && !name.contains("--")
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '-');
            assert!(well_formed, "{name:?}");
        }
    }

    /// ST.11 : « piste de sous-titres suivante » est liée à Ctrl+Maj+N, unique ; « Aléatoire » garde Ctrl+Maj+S et le temps
    /// restant Ctrl+Maj+T.
    #[test]
    fn given_the_next_subtitle_track_action_when_the_table_is_read_then_ctrl_shift_n_is_bound_and_unique() {
        let table = table();
        let none = state(false, false);
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        let resolve = |c| table.resolve(Input::Key(KeyCode::Char(c), ctrl_shift), none);
        assert_eq!(resolve('n'), Some(ActionId::NextSubtitleTrack));
        assert_eq!(resolve('s'), Some(ActionId::TogglePlaylistShuffle), "Aléatoire garde sa touche");
        assert_eq!(resolve('t'), Some(ActionId::ToggleRemaining), "le temps restant garde sa touche");
        assert_eq!(table.inputs_of(ActionId::NextSubtitleTrack).len(), 1);
    }

    // --- Sous-lot 2.9 : image par image vers l'avant (C76) -------------------------------------------------------------

    /// 4.7 : le raccourci a des modificateurs (D15), il est unique et atteignable au clavier.
    #[test]
    fn given_the_next_audio_track_action_when_the_table_is_read_then_ctrl_shift_u_is_bound_and_unique() {
        let table = table();
        let none = state(false, false);
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('u'), ctrl_shift), none), Some(ActionId::NextAudioTrack));
        assert_eq!(
            table.resolve(Input::Key(KeyCode::Char('u'), Modifiers { ctrl: false, alt: false, shift: false }), none),
            None
        );
        assert_eq!(ActionId::NextAudioTrack.name(), "next-audio-track");
        assert_eq!(table.inputs_of(ActionId::NextAudioTrack).len(), 1);
    }

    #[test]
    fn given_the_step_frame_action_when_the_table_is_read_then_ctrl_right_is_bound_with_a_stable_name() {
        let table = table();
        let none = state(false, false);
        assert_eq!(table.resolve(Input::Key(KeyCode::Right, Modifiers::CTRL), none), Some(ActionId::StepFrame));
        assert_eq!(ActionId::StepFrame.name(), "step-frame");
        assert_eq!(ActionId::from_name("step-frame"), Some(ActionId::StepFrame));
    }

    #[test]
    fn given_audio_delay_actions_when_the_table_is_read_then_ctrl_shift_g_k_r_are_bound_and_unique() {
        let table = table();
        let none = state(false, false);
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('g'), ctrl_shift), none), Some(ActionId::AudioDelayMinus));
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('k'), ctrl_shift), none), Some(ActionId::AudioDelayPlus));
        assert_eq!(table.resolve(Input::Key(KeyCode::Char('r'), ctrl_shift), none), Some(ActionId::AudioDelayReset));
        for c in ['g', 'k', 'r'] {
            assert_eq!(
                table.resolve(Input::Key(KeyCode::Char(c), Modifiers { ctrl: false, alt: false, shift: false }), none),
                None,
                "D15 : aucune lettre isolee pour {c}"
            );
        }
        assert_eq!(ActionId::AudioDelayMinus.name(), "audio-delay-minus");
        assert_eq!(ActionId::AudioDelayPlus.name(), "audio-delay-plus");
        assert_eq!(ActionId::AudioDelayReset.name(), "audio-delay-reset");
        assert_eq!(table.inputs_of(ActionId::AudioDelayMinus).len(), 1);
        assert_eq!(table.inputs_of(ActionId::AudioDelayPlus).len(), 1);
        assert_eq!(table.inputs_of(ActionId::AudioDelayReset).len(), 1);
    }
}
