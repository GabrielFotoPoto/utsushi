//! Menu contextuel (lots M.0 et M.2) : le contenu et la navigation clavier, sans fenêtre.
//!
//! Les entrées d'action appellent des actions existantes de la table (`Model::perform` reste le seul chemin
//! d'exécution) ; les touches affichées sont lues dans la table, jamais écrites ici. La section « Audio » (M.2) est un
//! sous-menu : une ligne par piste audio du fichier, la piste jouée cochée, les pistes illisibles barrées, atteignables
//! au clavier mais non activables, avec leur raison.

use crate::actions::{ActionId, ActionTable};
use crate::playlist::PlaylistState;

/// Longueur maximale (en caractères) d'un intitulé de piste montré à l'écran.
pub const MAX_LABEL_CHARS: usize = 40;

/// Caractère invisible ou de sens d'écriture, interdit dans un intitulé (même ensemble que `Title`).
pub fn is_invisible_char(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Intitulé affichable d'une piste : sans caractère de contrôle ni invisible, tronqué à `MAX_LABEL_CHARS` avec « ... ».
/// Appelée par le moteur et par le menu : l'affichage ne fait confiance à personne en amont.
pub fn display_label(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_control() && !is_invisible_char(*c)).collect();
    if clean.chars().count() > MAX_LABEL_CHARS {
        let kept: String = clean.chars().take(MAX_LABEL_CHARS - 3).collect();
        format!("{kept}...")
    } else {
        clean
    }
}

/// Les entrées d'action du premier niveau, dans l'ordre d'affichage (la ligne « Audio » vient après).
const ENTRIES: [ActionId; 6] = [
    ActionId::Open,
    ActionId::OpenFolder,
    ActionId::OpenSubtitles,
    ActionId::TogglePlaylist,
    ActionId::Properties,
    ActionId::Shortcuts,
];

/// Pourquoi une piste audio n'est pas activable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioReason {
    /// Pas de décodeur pour ce codec.
    Codec,
    /// Disposition de canaux non prise en charge.
    Layout,
    /// Fréquence d'échantillonnage hors bornes.
    Rate,
    /// Le décodeur l'a refusée à la lecture.
    Refused,
    /// Piste sans identifiant de conteneur : on ne peut pas la désigner.
    Unknown,
}

impl AudioReason {
    /// Identifiant stable, traduit par `Texts` (`ui/texts.slint`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Codec => "codec",
            Self::Layout => "layout",
            Self::Rate => "rate",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
        }
    }
}

/// Une piste audio telle que le menu la reçoit du moteur. L'intitulé est un texte brut déjà assaini.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioMenuEntry {
    /// Identifiant de piste du conteneur ; `None` : non désignable.
    pub track_id: Option<u32>,
    pub label: String,
    /// La piste jouée.
    pub active: bool,
    /// `Some` : la piste n'est pas activable.
    pub reason: Option<AudioReason>,
    /// Nom du codec, pour la raison « non prise en charge (DTS) » ; vide si inconnu.
    pub codec: String,
}

impl std::fmt::Debug for AudioMenuEntry {
    /// Sans l'intitulé, venu du fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioMenuEntry")
            .field("track_id", &self.track_id)
            .field("label_bytes", &self.label.len())
            .field("active", &self.active)
            .field("reason", &self.reason)
            .field("codec", &self.codec)
            .finish()
    }
}

/// Ce qu'une ligne déclenche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    Action(ActionId),
    /// La ligne « Audio » : ouvre le sous-menu.
    AudioSubmenu,
    /// Une piste audio, par son identifiant de conteneur.
    AudioTrack(u32),
    /// La piste de sous-titres externe chargée (lot T.2b) : la choisir la montre ou la cache.
    SubtitleTrack,
}

/// La piste de sous-titres externe telle que le menu la reçoit : son nom d'affichage (sans chemin) et si elle est affichée.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleMenuEntry {
    pub label: String,
    pub enabled: bool,
}

impl std::fmt::Debug for SubtitleMenuEntry {
    /// Sans le nom, venu d'un fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SubtitleMenuEntry(enabled: {})", self.enabled)
    }
}

/// Une ligne du menu.
#[derive(Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub target: MenuTarget,
    /// Intitulé brut d'une piste audio ; vide pour les lignes d'action (leur texte vient de la fenêtre).
    pub label: String,
    /// Touche liée dans la table, au format de `Input` (« Ctrl+Maj+P ») ; vide si l'action n'a pas de touche.
    pub shortcut: String,
    /// Case cochée (« Afficher la liste de lecture » ouverte, piste audio jouée).
    pub checked: bool,
    /// Ligne barrée : atteignable au clavier, mais Entrée ne fait rien.
    pub unavailable: bool,
    /// Raison d'une piste audio non activable.
    pub reason: Option<AudioReason>,
    /// Détail de la raison (nom du codec).
    pub detail: String,
}

impl std::fmt::Debug for MenuItem {
    /// Sans l'intitulé, venu du fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuItem")
            .field("target", &self.target)
            .field("label_bytes", &self.label.len())
            .field("checked", &self.checked)
            .field("unavailable", &self.unavailable)
            .field("reason", &self.reason)
            .finish()
    }
}

impl MenuItem {
    fn action(action: ActionId, shortcut: String, checked: bool, unavailable: bool) -> Self {
        Self {
            target: MenuTarget::Action(action),
            label: String::new(),
            shortcut,
            checked,
            unavailable,
            reason: None,
            detail: String::new(),
        }
    }

    /// Nom de l'action d'une ligne d'action ; `audio-submenu` ou `audio-track` pour les autres (texte de la fenêtre).
    pub fn kind(&self) -> &'static str {
        match self.target {
            MenuTarget::Action(action) => action.name(),
            MenuTarget::AudioSubmenu => "audio-submenu",
            MenuTarget::AudioTrack(_) => "audio-track",
            MenuTarget::SubtitleTrack => "subtitles-track",
        }
    }
}

/// Une touche du menu, déjà réduite à ce qu'il comprend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuPress {
    Up,
    Down,
    Left,
    Right,
    First,
    Last,
    Activate,
    Close,
    Other,
}

/// Ce que le programme doit faire après une touche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuStep {
    /// Rien ne change.
    Stay,
    /// La ligne sélectionnée change.
    Select(usize),
    /// Le niveau a changé : les lignes sont autres, le menu doit être redessiné et reposé.
    Reshape,
    /// Fermer le menu et exécuter cette action.
    Perform(ActionId),
    /// Fermer le menu et passer à cette piste audio (identifiant de conteneur).
    SelectAudioTrack(u32),
    /// Fermer le menu et montrer ou cacher la piste de sous-titres externe.
    ToggleSubtitles,
    /// Fermer le menu sans rien faire.
    Close,
}

/// Le niveau affiché.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuLevel {
    Main,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenu {
    main: Vec<MenuItem>,
    audio: Vec<MenuItem>,
    level: MenuLevel,
    selected: usize,
    /// Ligne sélectionnée du premier niveau, rendue au retour du sous-menu.
    main_selected: usize,
}

impl ContextMenu {
    /// Le menu pour l'état actuel de la liste de lecture et la table de touches en cours, sans piste audio ; la
    /// première entrée est sélectionnée.
    pub fn open(playlist: &PlaylistState, table: &ActionTable) -> ContextMenu {
        Self::open_with_audio(playlist, table, Vec::new())
    }

    /// Comme [`Self::open`], avec les pistes audio du fichier (aucune : pas d'entrée « Audio »).
    pub fn open_with_audio(playlist: &PlaylistState, table: &ActionTable, audio: Vec<AudioMenuEntry>) -> ContextMenu {
        let shortcut_of = |action| table.inputs_of(action).first().map(ToString::to_string).unwrap_or_default();
        let mut main: Vec<MenuItem> = ENTRIES
            .into_iter()
            .map(|action| {
                MenuItem::action(
                    action,
                    shortcut_of(action),
                    action == ActionId::TogglePlaylist && playlist.is_open(),
                    // Sans vidéo connue, « Ouvrir un fichier de sous-titres... » est barrée (`with_subtitles` la libère).
                    (action == ActionId::TogglePlaylist && playlist.is_empty()) || action == ActionId::OpenSubtitles,
                )
            })
            .collect();
        if !audio.is_empty() {
            main.push(MenuItem {
                target: MenuTarget::AudioSubmenu,
                label: String::new(),
                shortcut: shortcut_of(ActionId::NextAudioTrack),
                checked: false,
                unavailable: false,
                reason: None,
                detail: String::new(),
            });
        }
        let audio = audio.into_iter().map(Self::audio_item).collect();
        ContextMenu { main, audio, level: MenuLevel::Main, selected: 0, main_selected: 0 }
    }

    /// Dit au menu s'il y a une vidéo (sans elle, « Ouvrir un fichier de sous-titres... » reste barrée) et quelle piste de
    /// sous-titres externe est chargée : elle suit la ligne d'ouverture, cochée quand elle est affichée.
    pub fn with_subtitles(mut self, has_video: bool, track: Option<SubtitleMenuEntry>) -> ContextMenu {
        let Some(open) = self.main.iter().position(|item| item.target == MenuTarget::Action(ActionId::OpenSubtitles))
        else {
            return self;
        };
        self.main[open].unavailable = !has_video;
        if let Some(entry) = track {
            self.main.insert(
                open + 1,
                MenuItem {
                    target: MenuTarget::SubtitleTrack,
                    label: display_label(&entry.label),
                    shortcut: String::new(),
                    checked: entry.enabled,
                    unavailable: false,
                    reason: None,
                    detail: String::new(),
                },
            );
        }
        self
    }

    fn audio_item(entry: AudioMenuEntry) -> MenuItem {
        let reason = entry.reason.or(entry.track_id.is_none().then_some(AudioReason::Unknown));
        MenuItem {
            target: MenuTarget::AudioTrack(entry.track_id.unwrap_or(0)),
            label: display_label(&entry.label),
            shortcut: String::new(),
            checked: entry.active,
            unavailable: reason.is_some(),
            reason,
            detail: entry.codec,
        }
    }

    /// Les lignes du niveau affiché.
    pub fn items(&self) -> &[MenuItem] {
        match self.level {
            MenuLevel::Main => &self.main,
            MenuLevel::Audio => &self.audio,
        }
    }

    pub fn level(&self) -> MenuLevel {
        self.level
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Sélectionne une ligne (survol de la souris). Hors bornes : sans effet.
    pub fn select(&mut self, index: usize) {
        if index < self.items().len() {
            self.selected = index;
        }
    }

    /// Une action de la ligne `index` (clic) : comme Entrée sur cette ligne.
    pub fn activate(&mut self, index: usize) -> MenuStep {
        self.select(index);
        self.on_key(MenuPress::Activate)
    }

    fn open_audio_level(&mut self) -> MenuStep {
        self.main_selected = self.selected;
        self.level = MenuLevel::Audio;
        self.selected = self.audio.iter().position(|item| item.checked).unwrap_or(0);
        MenuStep::Reshape
    }

    fn back_to_main(&mut self) -> MenuStep {
        self.level = MenuLevel::Main;
        self.selected = self.main_selected.min(self.main.len() - 1);
        MenuStep::Reshape
    }

    pub fn on_key(&mut self, key: MenuPress) -> MenuStep {
        let last = self.items().len() - 1;
        let on_audio_row = matches!(self.items()[self.selected].target, MenuTarget::AudioSubmenu);
        let target = match key {
            MenuPress::Up => {
                if self.selected == 0 {
                    last
                } else {
                    self.selected - 1
                }
            }
            MenuPress::Down => {
                if self.selected == last {
                    0
                } else {
                    self.selected + 1
                }
            }
            MenuPress::First => 0,
            MenuPress::Last => last,
            MenuPress::Right => {
                return if on_audio_row && self.level == MenuLevel::Main {
                    self.open_audio_level()
                } else {
                    MenuStep::Stay
                };
            }
            MenuPress::Left => {
                return if self.level == MenuLevel::Audio { self.back_to_main() } else { MenuStep::Stay };
            }
            MenuPress::Activate => {
                let item = &self.items()[self.selected];
                return match item.target {
                    MenuTarget::AudioSubmenu => self.open_audio_level(),
                    MenuTarget::Action(_) | MenuTarget::AudioTrack(_) if item.unavailable => MenuStep::Stay,
                    MenuTarget::SubtitleTrack => MenuStep::ToggleSubtitles,
                    MenuTarget::Action(action) => MenuStep::Perform(action),
                    // La piste jouée : rien à demander.
                    MenuTarget::AudioTrack(_) if item.checked => MenuStep::Close,
                    MenuTarget::AudioTrack(track_id) => MenuStep::SelectAudioTrack(track_id),
                };
            }
            MenuPress::Close => {
                return if self.level == MenuLevel::Audio { self.back_to_main() } else { MenuStep::Close };
            }
            MenuPress::Other => return MenuStep::Stay,
        };
        self.selected = target;
        MenuStep::Select(target)
    }
}
