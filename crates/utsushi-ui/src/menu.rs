//! Menu contextuel (lots M.0 et M.2) : le contenu et la navigation clavier, sans fenêtre.
//!
//! Les entrées d'action appellent des actions existantes de la table (`Model::perform` reste le seul chemin
//! d'exécution) ; les touches affichées sont lues dans la table, jamais écrites ici. La section « Audio » (M.2) est un
//! sous-menu : une ligne par piste audio du fichier, la piste jouée cochée, les pistes illisibles barrées, atteignables
//! au clavier mais non activables, avec leur raison. La section « Sous-titres » (ST.11) suit le même modèle : « Désactivés »,
//! une ligne par piste intégrée (marques « Défaut », « Forcés », « SDH », « Langue préférée »), la piste externe chargée et
//! « Ouvrir un fichier de sous-titres... ». Le menu ne fait que proposer : il n'active jamais une piste de lui-même.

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
    ActionId::TogglePlaylist,
    ActionId::Equalizer,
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

/// Pourquoi une piste de sous-titres intégrée n'est pas activable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleMenuReason {
    /// Format inconnu ou qui n'est pas un format de sous-titres.
    Codec,
    /// Piste sans identifiant de conteneur : on ne peut pas la désigner.
    Unknown,
    /// Le fils de sous-titres l'a refusée à l'ouverture.
    Refused,
    /// Sous-titre en images (PGS, VobSub) : le dessin viendra avec un lot ultérieur (ST.14).
    Image,
}

impl SubtitleMenuReason {
    /// Identifiant stable, traduit par `Texts.menu-subtitle-note` (`ui/texts.slint`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Codec => "codec",
            Self::Unknown => "unknown",
            Self::Refused => "refused",
            Self::Image => "image",
        }
    }
}

/// Une piste de sous-titres intégrée telle que le menu la reçoit. L'intitulé est un texte brut du fichier : le menu
/// l'assainit et le tronque (`display_label`), il ne fait confiance à personne en amont.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleTrackMenuEntry {
    /// Identifiant de piste du conteneur ; `None` : non désignable.
    pub track_id: Option<u32>,
    pub label: String,
    /// La piste qui s'affiche en ce moment.
    pub active: bool,
    /// `Some` : la piste n'est pas activable.
    pub reason: Option<SubtitleMenuReason>,
    /// Nom du format (SRT, ASS, PGS...), vide si inconnu.
    pub codec: String,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    /// Sa langue est la langue préférée de l'utilisateur : elle est proposée en tête, jamais activée.
    pub preferred: bool,
}

impl std::fmt::Debug for SubtitleTrackMenuEntry {
    /// Sans l'intitulé, venu du fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleTrackMenuEntry")
            .field("track_id", &self.track_id)
            .field("label_bytes", &self.label.len())
            .field("active", &self.active)
            .field("reason", &self.reason)
            .finish()
    }
}

/// Le contenu du sous-menu « Sous-titres » : les pistes intégrées et la piste externe chargée (fichier choisi, non mémorisé).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtitleMenu {
    pub tracks: Vec<SubtitleTrackMenuEntry>,
    pub external: Option<SubtitleMenuEntry>,
}

/// Les marques d'une piste, montrées en pastilles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Badges {
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub preferred: bool,
}

/// Ce que le sous-menu « Début des vidéos du dossier » doit savoir (lot D-b3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntroMenu {
    /// Position de la vidéo à l'ouverture du menu, en secondes entières.
    pub position_secs: u32,
    /// Elle est dans les bornes d'un début.
    pub settable: bool,
    /// Le début qui s'applique aujourd'hui à ce dossier.
    pub retained: Option<u32>,
}

/// Ce que donnerait une taille du sous-menu « Taille de la fenêtre » (lot Z3) : le programme le tire du même calcul que
/// le redimensionnement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScaleChoice {
    /// La taille demandée, ou rien à en dire (fenêtre non mesurable, plein écran).
    #[default]
    Fits,
    /// Elle dépasse l'écran : elle y sera adaptée.
    Adapted,
    /// Plus petite que la fenêtre minimale : ligne barrée.
    TooSmall,
}

const SCALES: [ActionId; 5] = [
    ActionId::WindowScale25,
    ActionId::WindowScale50,
    ActionId::WindowScale100,
    ActionId::WindowScale150,
    ActionId::WindowScale200,
];

/// Force du mode nuit affichée dans le menu Audio (lot Son 0.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MenuNightStrength {
    Light,
    #[default]
    Medium,
    Strong,
}

impl MenuNightStrength {
    /// Identifiant stable, traduit par `Texts.audio-night-strength-tag` (`ui/texts.slint`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Medium => "medium",
            Self::Strong => "strong",
        }
    }
}

/// État de la normalisation entre fichiers (#7) montré dans le sous-menu Audio et l'OSD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuNormalizationStatus {
    /// Case décochée : aucune mention.
    #[default]
    Off,
    /// Analyse confinée en cours.
    Analyzing,
    /// Gain appliqué en dB entiers (non nul).
    Applied(i8),
    /// Analyse terminée sans effet sur ce fichier.
    NoEffect,
}

/// État des réglages Voix claires, Mode nuit et Même volume montrés dans le sous-menu Audio (lot Son / #7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioProcessingMenu {
    pub clear_voices: bool,
    pub clear_voices_db: u8,
    /// Vrai si la piste active a plus de 2 canaux (5.1 / 7.1) ; faux en mono/stéréo (« sans effet sur ce fichier »).
    pub multichannel: bool,
    pub night_mode: bool,
    pub night_strength: MenuNightStrength,
    pub normalize: bool,
    pub normalize_status: MenuNormalizationStatus,
}

/// Ce qu'une ligne déclenche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuTarget {
    Action(ActionId),
    /// La ligne « Audio » : ouvre le sous-menu.
    AudioSubmenu,
    /// Une piste audio, par son identifiant de conteneur.
    AudioTrack(u32),
    /// La piste audio externe chargée (lot Son 0.5) : la choisir la réactive si elle était décochée.
    ExternalAudioTrack,
    /// La ligne « Décalage audio » dans le sous-menu Audio : ouvre le sous-menu de réglage.
    AudioDelaySubmenu,
    /// La ligne « Voix claires » dans le sous-menu Audio (cochable même en mono/stéréo).
    ToggleClearVoices,
    /// La ligne « Mode nuit » dans le sous-menu Audio.
    ToggleNightMode,
    /// La ligne « Même volume pour tous les fichiers » dans le sous-menu Audio (#7).
    ToggleNormalize,
    /// La ligne « Sous-titres » : ouvre le sous-menu (ST.11).
    SubtitleSubmenu,
    /// La ligne « Début des vidéos du dossier » : ouvre le sous-menu (lot D-b3).
    IntroSubmenu,
    /// La ligne « Taille de la fenêtre » : ouvre le sous-menu (lot Z3).
    ScaleSubmenu,
    /// « Commencer les vidéos de ce dossier ici », avec la position montrée.
    IntroSet(u32),
    /// « Choisir le début... » : ouvre la boîte de saisie du début.
    IntroChoose,
    /// « Ne plus passer le début ».
    IntroForget,
    /// « Désactivés » : plus aucun sous-titre à l'écran.
    SubtitleOff,
    /// Une piste de sous-titres intégrée, par son identifiant de conteneur.
    SubtitleEmbedded(u32),
    /// La piste de sous-titres externe chargée (lot T.2b) : la choisir la montre ou la cache.
    SubtitleTrack,
    /// « À propos d'Utsushi » (lot A1), sous Windows.
    About,
}

/// La piste audio externe telle que le menu la reçoit : son nom assaini (sans chemin) et si elle joue.
#[derive(Clone, PartialEq, Eq)]
pub struct ExternalAudioMenuEntry {
    pub label: String,
    pub active: bool,
}

impl std::fmt::Debug for ExternalAudioMenuEntry {
    /// Sans le nom, venu d'un fichier (C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalAudioMenuEntry")
            .field("label_bytes", &self.label.len())
            .field("active", &self.active)
            .finish()
    }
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
    /// Raison d'une piste de sous-titres non activable.
    pub subtitle_reason: Option<SubtitleMenuReason>,
    /// Pastilles d'une piste de sous-titres.
    pub badges: Badges,
    /// Taille de fenêtre qui dépasse l'écran : « adapté à l'écran », ligne active.
    pub adapted: bool,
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
            subtitle_reason: None,
            badges: Badges::default(),
            adapted: false,
        }
    }

    fn row(target: MenuTarget, label: String, checked: bool, unavailable: bool) -> Self {
        Self {
            target,
            label,
            shortcut: String::new(),
            checked,
            unavailable,
            reason: None,
            detail: String::new(),
            subtitle_reason: None,
            badges: Badges::default(),
            adapted: false,
        }
    }

    /// Nom de l'action d'une ligne d'action ; `audio-submenu` ou `audio-track` pour les autres (texte de la fenêtre).
    pub fn kind(&self) -> &'static str {
        match self.target {
            MenuTarget::Action(action) => action.name(),
            MenuTarget::AudioSubmenu => "audio-submenu",
            MenuTarget::AudioTrack(_) => "audio-track",
            MenuTarget::ExternalAudioTrack => "audio-external-track",
            MenuTarget::AudioDelaySubmenu => "audio-delay-submenu",
            MenuTarget::ToggleClearVoices => "audio-clear-voices",
            MenuTarget::ToggleNightMode => "audio-night-mode",
            MenuTarget::ToggleNormalize => "audio-normalize",
            MenuTarget::SubtitleSubmenu => "subtitles-submenu",
            MenuTarget::IntroSubmenu => "intro-submenu",
            MenuTarget::IntroSet(_) => "intro-set",
            MenuTarget::IntroChoose => "intro-choose",
            MenuTarget::IntroForget => "intro-forget",
            MenuTarget::ScaleSubmenu => "scale-submenu",
            MenuTarget::SubtitleOff => "subtitles-off",
            MenuTarget::SubtitleEmbedded(_) => "subtitles-embedded",
            MenuTarget::SubtitleTrack => "subtitles-track",
            MenuTarget::About => "about",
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
    /// Fermer le menu et ouvrir « À propos » (lot A1).
    About,
    /// La ligne sélectionnée change.
    Select(usize),
    /// Le niveau a changé : les lignes sont autres, le menu doit être redessiné et reposé.
    Reshape,
    /// Fermer le menu et exécuter cette action.
    Perform(ActionId),
    /// Fermer le menu et passer à cette piste audio (identifiant de conteneur).
    SelectAudioTrack(u32),
    /// Fermer le menu et basculer « Voix claires ».
    ToggleClearVoices,
    /// Fermer le menu et basculer « Mode nuit ».
    ToggleNightMode,
    /// Fermer le menu et basculer « Même volume pour tous les fichiers » (#7).
    ToggleNormalize,
    /// Fermer le menu et réactiver la piste audio externe chargée (lot Son 0.5).
    SelectExternalAudio,
    /// Fermer le menu et montrer ou cacher la piste de sous-titres externe.
    ToggleSubtitles,
    /// Fermer le menu et afficher cette piste de sous-titres intégrée (identifiant de conteneur).
    SelectSubtitleTrack(u32),
    /// Fermer le menu et ne plus afficher aucun sous-titre.
    DisableSubtitles,
    /// Fermer le menu et retenir ce début pour le dossier.
    SetIntro(u32),
    /// Fermer le menu et ouvrir la boîte de saisie du début du dossier.
    ChooseIntro,
    /// Fermer le menu et ne plus passer le début du dossier.
    ForgetIntro,
    /// Fermer le menu sans rien faire.
    Close,
}

/// Le niveau affiché.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuLevel {
    Main,
    Audio,
    AudioDelay,
    Subtitles,
    Intro,
    Scale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenu {
    main: Vec<MenuItem>,
    audio: Vec<MenuItem>,
    audio_delay: Vec<MenuItem>,
    subtitles: Vec<MenuItem>,
    intro: Vec<MenuItem>,
    scale: Vec<MenuItem>,
    /// Touches des cinq tailles (aucune sur macOS), lues dans la table à l'ouverture.
    scale_shortcuts: [String; 5],
    /// Touches du décalage audio (avancer, retarder, remettre à 0 ms), lues dans la table à l'ouverture.
    audio_delay_shortcuts: [String; 3],
    level: MenuLevel,
    selected: usize,
    /// Ligne sélectionnée du premier niveau, rendue au retour du sous-menu.
    main_selected: usize,
    /// Ligne sélectionnée du sous-menu Audio, rendue au retour du sous-menu Décalage audio.
    audio_selected: usize,
    /// Touche de « Piste audio suivante », lue dans la table à l'ouverture.
    audio_shortcut: String,
    /// Touche de « Sous-titres » (piste suivante), lue dans la table à l'ouverture.
    table_shortcut: String,
}

impl ContextMenu {
    /// Le menu pour l'état actuel de la liste de lecture et la table de touches en cours, sans piste audio ; la
    /// première entrée est sélectionnée.
    pub fn open(playlist: &PlaylistState, table: &ActionTable) -> ContextMenu {
        Self::open_with_audio(playlist, table, Vec::new())
    }

    /// Ajoute l'entrée « Chapitres... » au menu principal (cochée si ouverte, grisée si indisponible),
    /// avec le raccourci lu dans la table d'actions.
    pub fn with_chapters(mut self, open: bool, unavailable: bool, table: &ActionTable) -> ContextMenu {
        let pos = self
            .main
            .iter()
            .position(|it| it.target == MenuTarget::Action(ActionId::TogglePlaylist))
            .map_or(self.main.len(), |i| i + 1);
        let shortcut = table.inputs_of(ActionId::ToggleChapters).first().map(ToString::to_string).unwrap_or_default();
        let item = MenuItem::action(ActionId::ToggleChapters, shortcut, open, unavailable);
        self.main.insert(pos, item);
        self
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
                    action == ActionId::TogglePlaylist && playlist.is_empty(),
                )
            })
            .collect();
        if !audio.is_empty() {
            let mut row = MenuItem::row(MenuTarget::AudioSubmenu, String::new(), false, false);
            row.shortcut = shortcut_of(ActionId::NextAudioTrack);
            main.push(row);
        }
        let audio = audio.into_iter().map(Self::audio_item).collect();
        ContextMenu {
            main,
            audio,
            audio_delay: Vec::new(),
            subtitles: Vec::new(),
            intro: Vec::new(),
            scale: Vec::new(),
            // Les caractères AZERTY sont la même touche que le chiffre : seul le chiffre est montré.
            scale_shortcuts: SCALES.map(|action| {
                let inputs = table.inputs_of(action).into_iter().map(|input| input.to_string());
                inputs.into_iter().find(|keys| keys.ends_with(|c: char| c.is_ascii_digit())).unwrap_or_default()
            }),
            audio_delay_shortcuts: [
                shortcut_of(ActionId::AudioDelayMinus),
                shortcut_of(ActionId::AudioDelayPlus),
                shortcut_of(ActionId::AudioDelayReset),
            ],
            level: MenuLevel::Main,
            selected: 0,
            main_selected: 0,
            audio_selected: 0,
            audio_shortcut: shortcut_of(ActionId::NextAudioTrack),
            table_shortcut: shortcut_of(ActionId::NextSubtitleTrack),
        }
    }

    /// Ajoute les entrees de capture d'image (« Capturer l'image... » et « Copier l'image »), desactivees sans video
    /// (issue #75, critere 7).
    pub fn with_capture(mut self, has_video: bool, table: &ActionTable) -> ContextMenu {
        let shortcut_of = |action| table.inputs_of(action).first().map(ToString::to_string).unwrap_or_default();
        let insert_at = self
            .main
            .iter()
            .position(|item| item.target == MenuTarget::Action(ActionId::Properties))
            .map_or(self.main.len(), |pos| pos + 1);
        let save = MenuItem::action(ActionId::CaptureImage, shortcut_of(ActionId::CaptureImage), false, !has_video);
        let copy = MenuItem::action(ActionId::CopyImage, shortcut_of(ActionId::CopyImage), false, !has_video);
        self.main.insert(insert_at, copy);
        self.main.insert(insert_at, save);
        self
    }

    /// Ajoute la piste audio externe éventuelle et l'entrée « Ouvrir un fichier audio... » dans le sous-menu Audio
    /// lorsqu'une vidéo est ouverte (lot Son 0.5, y compris sur une vidéo sans piste audio interne, CB4).
    pub fn with_external_audio(mut self, has_video: bool, external: Option<ExternalAudioMenuEntry>) -> ContextMenu {
        if !has_video {
            return self;
        }
        if !self.main.iter().any(|item| item.target == MenuTarget::AudioSubmenu) {
            let mut row = MenuItem::row(MenuTarget::AudioSubmenu, String::new(), false, false);
            row.shortcut = self.audio_shortcut.clone();
            let pos =
                self.main.iter().position(|item| item.target == MenuTarget::SubtitleSubmenu).unwrap_or(self.main.len());
            self.main.insert(pos, row);
        }
        let insert_at =
            self.audio.iter().position(|item| item.target == MenuTarget::AudioDelaySubmenu).unwrap_or(self.audio.len());
        let mut added = Vec::new();
        if let Some(entry) = external {
            added.push(MenuItem::row(MenuTarget::ExternalAudioTrack, display_label(&entry.label), entry.active, false));
        }
        added.push(MenuItem::action(ActionId::OpenExternalAudio, String::new(), false, false));
        self.audio.splice(insert_at..insert_at, added);
        self
    }

    /// Ajoute la ligne « Décalage audio » (et son sous-menu Avancer / Retarder / 0 ms) dans le sous-menu Audio
    /// lorsqu'il existe au moins une piste audio (lot Son 0.5).
    pub fn with_audio_delay(mut self, delay_ms: i32, step_ms: i32) -> ContextMenu {
        if self.audio.is_empty() {
            return self;
        }
        let mut delay_row = MenuItem::row(MenuTarget::AudioDelaySubmenu, String::new(), false, false);
        delay_row.shortcut = if delay_ms > 0 { format!("+{delay_ms} ms") } else { format!("{delay_ms} ms") };
        self.audio.push(delay_row);

        let mut minus =
            MenuItem::action(ActionId::AudioDelayMinus, self.audio_delay_shortcuts[0].clone(), false, false);
        minus.detail = format!("-{step_ms} ms");
        let mut plus = MenuItem::action(ActionId::AudioDelayPlus, self.audio_delay_shortcuts[1].clone(), false, false);
        plus.detail = format!("+{step_ms} ms");
        let reset = MenuItem::action(ActionId::AudioDelayReset, self.audio_delay_shortcuts[2].clone(), false, false);
        self.audio_delay = vec![minus, plus, reset];
        self
    }

    /// Ajoute les lignes « Voix claires » et « Mode nuit » dans le sous-menu Audio lorsqu'il existe au moins une piste.
    /// « Voix claires » reste cochable même en mono/stéréo, avec la mention « sans effet sur ce fichier ».
    pub fn with_audio_processing(mut self, opts: AudioProcessingMenu) -> ContextMenu {
        if self.audio.is_empty() {
            return self;
        }
        let mut voices = MenuItem::row(MenuTarget::ToggleClearVoices, String::new(), opts.clear_voices, false);
        if opts.multichannel {
            voices.shortcut = format!("+{} dB", opts.clear_voices_db);
        } else {
            voices.detail = "no-effect".to_owned();
        }
        self.audio.push(voices);

        let mut night = MenuItem::row(MenuTarget::ToggleNightMode, String::new(), opts.night_mode, false);
        night.detail = opts.night_strength.id().to_owned();
        self.audio.push(night);

        let mut normalize = MenuItem::row(MenuTarget::ToggleNormalize, String::new(), opts.normalize, false);
        if opts.normalize {
            match opts.normalize_status {
                MenuNormalizationStatus::Off => {}
                MenuNormalizationStatus::Analyzing => normalize.detail = "analyzing".to_owned(),
                MenuNormalizationStatus::NoEffect | MenuNormalizationStatus::Applied(0) => {
                    normalize.detail = "no-effect".to_owned();
                }
                MenuNormalizationStatus::Applied(db) => {
                    normalize.shortcut = if db > 0 { format!("+{db} dB") } else { format!("{db} dB") };
                }
            }
        }
        self.audio.push(normalize);
        self
    }

    /// Ajoute la section « Sous-titres » (ST.11) : `None` quand il n'y a pas de vidéo (pas de section, comme « Audio » sans
    /// piste). Le sous-menu propose toujours « Désactivés » (cochée quand rien ne s'affiche) et « Ouvrir un fichier de
    /// sous-titres... ». Les pistes de la langue préférée passent en tête (ordre du fichier gardé dans chaque groupe), sans
    /// jamais être cochées d'office.
    pub fn with_subtitles(mut self, menu: Option<SubtitleMenu>) -> ContextMenu {
        let Some(menu) = menu else { return self };
        let mut rows = Vec::new();
        let mut tracks = menu.tracks;
        tracks.sort_by_key(|track| !track.preferred);
        let nothing_shown =
            !tracks.iter().any(|track| track.active) && !menu.external.as_ref().is_some_and(|e| e.enabled);
        rows.push(MenuItem::row(MenuTarget::SubtitleOff, String::new(), nothing_shown, false));
        rows.extend(tracks.into_iter().map(Self::subtitle_item));
        if let Some(entry) = menu.external {
            rows.push(MenuItem::row(MenuTarget::SubtitleTrack, display_label(&entry.label), entry.enabled, false));
        }
        rows.push(MenuItem::action(ActionId::OpenSubtitles, String::new(), false, false));
        let mut root = MenuItem::row(MenuTarget::SubtitleSubmenu, String::new(), false, false);
        root.shortcut = self.table_shortcut.clone();
        self.main.push(root);
        self.subtitles = rows;
        self
    }

    /// Ajoute la ligne « Début des vidéos du dossier » (lot D-b3) ; `None` quand il n'y a pas de vidéo : la ligne est
    /// alors barrée et n'ouvre rien (maquette 1.2).
    pub fn with_intro(mut self, menu: Option<IntroMenu>) -> ContextMenu {
        let Some(menu) = menu else {
            self.main.push(MenuItem::row(MenuTarget::IntroSubmenu, String::new(), false, true));
            return self;
        };
        let time = |secs: u32| format!("{}:{:02}", secs / 60, secs % 60);
        let retained = menu.retained.map(time);
        self.intro = vec![
            MenuItem::row(MenuTarget::IntroSet(menu.position_secs), time(menu.position_secs), false, !menu.settable),
            MenuItem::row(MenuTarget::IntroChoose, String::new(), false, false),
            MenuItem::row(MenuTarget::IntroForget, retained.unwrap_or_default(), false, menu.retained.is_none()),
        ];
        self.main.push(MenuItem::row(MenuTarget::IntroSubmenu, String::new(), false, false));
        self
    }

    /// Ajoute la ligne « Taille de la fenêtre » (lot Z3) ; `None` quand il n'y a pas de vidéo : la ligne est alors barrée
    /// et n'ouvre rien. Aucune ligne n'est cochée : c'est une commande, rien n'est gardé.
    pub fn with_scale(mut self, choices: Option<[ScaleChoice; 5]>) -> ContextMenu {
        self.main.push(MenuItem::row(MenuTarget::ScaleSubmenu, String::new(), false, choices.is_none()));
        let Some(choices) = choices else { return self };
        self.scale = SCALES
            .into_iter()
            .zip(self.scale_shortcuts.clone())
            .zip(choices)
            .map(|((action, shortcut), choice)| {
                let mut item = MenuItem::action(action, shortcut, false, choice == ScaleChoice::TooSmall);
                item.adapted = choice == ScaleChoice::Adapted;
                item
            })
            .collect();
        self
    }

    /// Ajoute la ligne « À propos d'Utsushi » (lot A1), la dernière du menu.
    pub fn with_about(mut self) -> ContextMenu {
        self.main.push(MenuItem::row(MenuTarget::About, String::new(), false, false));
        self
    }

    fn subtitle_item(entry: SubtitleTrackMenuEntry) -> MenuItem {
        let reason = entry.reason.or(entry.track_id.is_none().then_some(SubtitleMenuReason::Unknown));
        let mut item = MenuItem::row(
            MenuTarget::SubtitleEmbedded(entry.track_id.unwrap_or(0)),
            display_label(&entry.label),
            entry.active,
            reason.is_some(),
        );
        item.subtitle_reason = reason;
        item.detail = entry.codec;
        item.badges = Badges {
            default: entry.default,
            forced: entry.forced,
            hearing_impaired: entry.hearing_impaired,
            preferred: entry.preferred,
        };
        item
    }

    fn audio_item(entry: AudioMenuEntry) -> MenuItem {
        let reason = entry.reason.or(entry.track_id.is_none().then_some(AudioReason::Unknown));
        let mut item = MenuItem::row(
            MenuTarget::AudioTrack(entry.track_id.unwrap_or(0)),
            display_label(&entry.label),
            entry.active,
            reason.is_some(),
        );
        item.reason = reason;
        item.detail = entry.codec;
        item
    }

    /// Les lignes du niveau affiché.
    pub fn items(&self) -> &[MenuItem] {
        match self.level {
            MenuLevel::Main => &self.main,
            MenuLevel::Audio => &self.audio,
            MenuLevel::AudioDelay => &self.audio_delay,
            MenuLevel::Subtitles => &self.subtitles,
            MenuLevel::Intro => &self.intro,
            MenuLevel::Scale => &self.scale,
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

    /// Ouvre un sous-menu : la ligne cochée (piste jouée ou affichée) est sélectionnée, sinon la première.
    fn open_level(&mut self, level: MenuLevel) -> MenuStep {
        if self.level == MenuLevel::Main {
            self.main_selected = self.selected;
        } else if self.level == MenuLevel::Audio {
            self.audio_selected = self.selected;
        }
        self.level = level;
        self.selected = self.items().iter().position(|item| item.checked).unwrap_or(0);
        MenuStep::Reshape
    }

    fn back_one_level(&mut self) -> MenuStep {
        if self.level == MenuLevel::AudioDelay {
            self.level = MenuLevel::Audio;
            self.selected = self.audio_selected.min(self.audio.len().saturating_sub(1));
        } else {
            self.level = MenuLevel::Main;
            self.selected = self.main_selected.min(self.main.len().saturating_sub(1));
        }
        MenuStep::Reshape
    }

    pub fn on_key(&mut self, key: MenuPress) -> MenuStep {
        let last = self.items().len() - 1;
        let item = &self.items()[self.selected];
        let submenu = match item.target {
            MenuTarget::AudioSubmenu => Some(MenuLevel::Audio),
            MenuTarget::AudioDelaySubmenu => Some(MenuLevel::AudioDelay),
            MenuTarget::SubtitleSubmenu => Some(MenuLevel::Subtitles),
            MenuTarget::IntroSubmenu if !item.unavailable => Some(MenuLevel::Intro),
            MenuTarget::ScaleSubmenu if !item.unavailable => Some(MenuLevel::Scale),
            _ => None,
        };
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
                return match submenu {
                    Some(level) => self.open_level(level),
                    None => MenuStep::Stay,
                };
            }
            MenuPress::Left => {
                return if self.level == MenuLevel::Main { MenuStep::Stay } else { self.back_one_level() };
            }
            MenuPress::Activate => {
                let item = &self.items()[self.selected];
                return match item.target {
                    MenuTarget::AudioSubmenu => self.open_level(MenuLevel::Audio),
                    MenuTarget::AudioDelaySubmenu => self.open_level(MenuLevel::AudioDelay),
                    MenuTarget::SubtitleSubmenu => self.open_level(MenuLevel::Subtitles),
                    MenuTarget::Action(_)
                    | MenuTarget::AudioTrack(_)
                    | MenuTarget::SubtitleEmbedded(_)
                    | MenuTarget::IntroSet(_)
                    | MenuTarget::IntroChoose
                    | MenuTarget::IntroForget
                    | MenuTarget::IntroSubmenu
                    | MenuTarget::ScaleSubmenu
                        if item.unavailable =>
                    {
                        MenuStep::Stay
                    }
                    MenuTarget::SubtitleTrack => MenuStep::ToggleSubtitles,
                    MenuTarget::Action(action) => MenuStep::Perform(action),
                    // Les sous-titres déjà affichés ou coupés : rien à demander.
                    MenuTarget::SubtitleEmbedded(_) | MenuTarget::SubtitleOff if item.checked => MenuStep::Close,
                    MenuTarget::AudioTrack(track_id) => MenuStep::SelectAudioTrack(track_id),
                    MenuTarget::ToggleClearVoices => MenuStep::ToggleClearVoices,
                    MenuTarget::ToggleNightMode => MenuStep::ToggleNightMode,
                    MenuTarget::ToggleNormalize => MenuStep::ToggleNormalize,
                    MenuTarget::ExternalAudioTrack => MenuStep::SelectExternalAudio,
                    MenuTarget::SubtitleEmbedded(track_id) => MenuStep::SelectSubtitleTrack(track_id),
                    MenuTarget::SubtitleOff => MenuStep::DisableSubtitles,
                    MenuTarget::IntroSubmenu => self.open_level(MenuLevel::Intro),
                    MenuTarget::IntroSet(secs) => MenuStep::SetIntro(secs),
                    MenuTarget::IntroChoose => MenuStep::ChooseIntro,
                    MenuTarget::IntroForget => MenuStep::ForgetIntro,
                    MenuTarget::ScaleSubmenu => self.open_level(MenuLevel::Scale),
                    MenuTarget::About => MenuStep::About,
                };
            }
            MenuPress::Close => {
                return if self.level == MenuLevel::Main { MenuStep::Close } else { self.back_one_level() };
            }
            MenuPress::Other => return MenuStep::Stay,
        };
        self.selected = target;
        MenuStep::Select(target)
    }
}
