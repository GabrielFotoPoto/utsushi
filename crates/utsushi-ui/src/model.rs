//! Modèle de la fenêtre du lecteur : l'état que l'interface montre et **l'unique chemin** par lequel une action
//! s'exécute (C39). Logique pure, sans fenêtre ni processus : clavier, souris et boutons produisent tous une
//! [`ActionId`] (par la table pour le clavier et la souris, directement pour un bouton) qui passe par
//! [`Model::perform`] ; le modèle répond par des [`Effect`] que le programme exécute (commande au moteur de
//! lecture, dialogue, plein écran).

use std::time::Duration;

use crate::actions::{ActionId, ActionTable, ContextState, Gesture, Input};
use crate::errors::UserError;
use crate::format_time;
use crate::osd::OsdMessage;
use crate::playlist::PlaylistState;
use crate::temps::{TimeError, parse_intro_seconds, parse_time, right_time_text};

/// Pas du seek des flèches et de la molette (C40, C21), en microsecondes.
pub const STEP_US: i64 = 5_000_000;
/// Un seek ne vise jamais exactement la fin : une cible à la durée donne `Eos` sans image. La dernière image
/// reste atteignable à 100 ms près.
pub const END_GUARD_US: i64 = 100_000;
/// Les deux sauts de plus que le pas de 5 s (D14 : fixes, sans réglage au lot 2).
pub const MEDIUM_STEP_US: i64 = 30_000_000;
pub const LONG_STEP_US: i64 = 300_000_000;
/// Pas du volume à la molette, avec les flèches Haut / Bas et Ctrl+Haut / Ctrl+Bas (2.13), en points de pourcentage.
pub const VOLUME_STEP: i32 = 5;
/// Au plus ce nombre de caractères de la saisie refusée est recopié dans le message d'erreur.
const GOTO_ECHO_CHARS: usize = 32;
/// Deux clics espacés d'au plus ce délai forment un double clic (valeur courante de Windows : 500 ms).
pub const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(500);

/// Ce que la zone principale montre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// Aucun fichier : zone de dépôt et bouton d'ouverture.
    Empty,
    /// Fichier en cours d'analyse ou de démarrage : la première image n'est pas encore là.
    Opening,
    /// Une vidéo est ouverte (en lecture, en pause ou terminée).
    Video,
    /// Une erreur lisible remplace la zone vidéo (C8 à C11).
    Error(UserError),
}

/// L'état de la lecture que la fenêtre dit sous la barre de commandes. Le texte vient de `Texts.status`
/// (`ui/texts.slint`, traduit) : [`Status::code`] est le numéro qu'il attend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Empty,
    Opening,
    Playing,
    Ended,
    Paused,
    Failed,
}

impl Status {
    pub const ALL: [Status; 6] =
        [Status::Empty, Status::Opening, Status::Playing, Status::Ended, Status::Paused, Status::Failed];

    /// Le numéro de l'état dans `Texts.status` : l'ordre de `ALL`.
    pub fn code(self) -> i32 {
        match self {
            Status::Empty => 0,
            Status::Opening => 1,
            Status::Playing => 2,
            Status::Ended => 3,
            Status::Paused => 4,
            Status::Failed => 5,
        }
    }
}

/// Seuil pour « Chapitre précédent » (#76) : au-delà de 3 s dans le chapitre courant, revient au début de ce chapitre.
pub const CHAPTER_PREV_THRESHOLD_US: i64 = 3_000_000;

/// Chapitre d'un fichier vidéo transmis au modèle UI (#76) : temps de début en microsecondes et titre déjà assaini.
/// `Debug` masque le texte du titre (donnée issue du fichier, règle C29).
#[derive(Clone, PartialEq, Eq)]
pub struct Chapter {
    pub start_us: i64,
    pub title: String,
}

impl std::fmt::Debug for Chapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chapter").field("start_us", &self.start_us).field("title_bytes", &self.title.len()).finish()
    }
}

/// Ce que le programme doit faire en réponse à une action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Rate(i32),
    /// Dialogue d'ouverture natif (D6).
    OpenDialog,
    Pause,
    Resume,
    /// Se placer à `target_us`. `serial` identifie la demande : le moteur le rend avec les positions qu'il
    /// annonce ensuite, et le modèle ignore celles d'avant ce seek.
    Seek {
        target_us: i64,
        serial: u32,
    },
    SetFullscreen(bool),
    /// Le panneau des préférences vient de s'ouvrir (la pause et la sortie du plein écran, s'il y a lieu, sont
    /// des effets à part, rendus avant) : le programme y recopie les réglages en cours.
    OpenPreferences,
    /// Un retour à l'écran à montrer sur la vidéo (sous-lot 2.8) : il suit toujours l'effet qui l'a causé.
    Osd(OsdMessage),
    /// Donne le focus clavier à la barre du plein écran (C37).
    FocusBar,
    /// Ouvrir le fichier qui suit celui qui est affiché, dans son dossier (2.4, C81). Le modèle ne connaît pas de
    /// chemin : c'est le programme qui sait quel fichier est affiché.
    NextFile,
    /// Ouvrir le fichier qui précède celui qui est affiché (2.4, C81).
    PreviousFile,
    /// Montrer le fichier affiché dans l'Explorateur (2.4, C83).
    OpenLocation,
    /// Fermer le fichier affiché sans quitter le lecteur (2.4, C84) : le programme enregistre la reprise, arrête le
    /// décodeur, puis rend la main au modèle (`Model::closed`).
    CloseFile,
    /// Inverse « toujours au-dessus » : le réglage est dans les préférences, que le modèle ne connaît pas
    /// (sous-lot 2.6, C88). Le programme lit la valeur, l'inverse, l'enregistre et applique le niveau de fenêtre.
    ToggleAlwaysOnTop,
    /// Avancer d'une image puis rester en pause (sous-lot 2.9, C66 à C68).
    StepFrame,
    /// Quitter le lecteur à la fin de la lecture (2.5, C60) : fermeture normale, ressources libérées.
    Quit,
    /// Démarre ou arrête le sondage du débit vidéo, une fois par seconde (2.16, C74) ; `bool` est le nouvel état
    /// (montré ou non). Désactivé : aucun coût, le programme ne sonde plus.
    ToggleBitrate(bool),
    /// Volume réglé, en pour cent de 0 à 100 (2.13) : le programme le transmet au moteur et au pipeline audio.
    Volume(i32),
    /// Dialogue d'ouverture de dossier natif (S.7 vidéo, D20).
    OpenFolderDialog,
    /// Lancer l'entrée `index` de la liste de lecture active (S.7 vidéo).
    PlayPlaylistIndex(usize),
    /// Placer le focus clavier dans la liste de lecture (Ctrl+Maj+P).
    FocusPlaylist,
    /// Placer le focus clavier dans la liste des chapitres (Ctrl+Maj+C, #76).
    FocusChapters,
    /// Rendre le focus clavier à la fenêtre principale (Échap sur la liste).
    FocusWindow,
    /// Ouvrir le menu contextuel (lot M.0) : le programme place la fenêtre du menu, le contenu vient de `menu`.
    OpenContextMenu,
    /// Passer à la piste audio lisible suivante (lot M.1) : le moteur connaît les pistes et répond par un retour à l'écran.
    NextAudioTrack,
    /// Avancer le son d'un pas (`-pas`, lot Son 0.5).
    AudioDelayMinus,
    /// Retarder le son d'un pas (`+pas`, lot Son 0.5).
    AudioDelayPlus,
    /// Remettre le décalage audio à `0 ms` (lot Son 0.5).
    AudioDelayReset,
    /// Passer à la piste de sous-titres suivante, en cycle (lot ST.11) : le programme connaît les pistes et répond par un
    /// retour à l'écran.
    NextSubtitleTrack,
    /// Ouvrir le sélecteur de fichier audio externe (lot Son 0.5).
    OpenExternalAudioDialog,
    /// Ouvrir le sélecteur de fichier de sous-titres (lot T.2b).
    OpenSubtitleDialog,
    /// Afficher la piste de sous-titres intégrée d'identifiant `track_id` (lot ST.10) : produit par le menu et le raccourci
    /// de piste (ST.11) ; refusé avec un avis si la piste est illisible, la précédente reste alors active.
    SelectSubtitleTrack(u32),
    /// Ouvre ou ferme la fenêtre flottante des raccourcis clavier.
    SetShortcutsOpen(bool),
    /// Ouvre ou ferme la fenêtre flottante de l'égaliseur (lot E3).
    SetEqualizerOpen(bool),
    /// Ouvrir la fenêtre Propriétés (lot T2, Ctrl+P ou menu contextuel).
    OpenProperties,
    /// Mettre la fenêtre à ce pourcentage de la vidéo (lot Z) : le programme mesure la fenêtre et l'écran.
    ScaleWindow(u32),
    /// Retenir ce début, en secondes, pour le dossier du fichier affiché (saisie directe du début).
    SetIntro(u32),
    /// Enregistrer l'image courante en PNG (issue #75).
    CaptureImage,
    /// Copier l'image courante dans le presse-papiers (issue #75).
    CopyImage,
    /// Annuler l'ecran de choix du dossier de capture (issue #75).
    CancelCapturePrompt,
    /// Passer au bouton suivant de l'ecran de choix du dossier de capture.
    CycleCapturePromptFocus,
}

/// L'action choisie pour la fin de la lecture (2.5, C60). Rien n'est enregistré : au prochain lancement, « Rien ».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndAction {
    Nothing,
    NextFile,
    CloseFile,
    Quit,
}

impl EndAction {
    pub const ALL: [EndAction; 4] = [EndAction::Nothing, EndAction::NextFile, EndAction::CloseFile, EndAction::Quit];

    /// Le numéro de l'action dans `Texts.end-action-label` et le choix en ligne : l'ordre de `ALL`.
    pub fn code(self) -> i32 {
        match self {
            EndAction::Nothing => 0,
            EndAction::NextFile => 1,
            EndAction::CloseFile => 2,
            EndAction::Quit => 3,
        }
    }

    pub fn from_code(code: i32) -> Option<EndAction> {
        EndAction::ALL.into_iter().find(|action| action.code() == code)
    }

    /// L'action suivante du cycle (Ctrl+Maj+L) : Rien, Fichier suivant, Fermer, Quitter, puis Rien.
    pub fn next(self) -> EndAction {
        EndAction::from_code((self.code() + 1) % 4).expect("le cycle reste dans la liste")
    }
}

/// Pourquoi le repère B est refusé (C58). Le genre seul est gardé ici : le message est traduit par l'interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerErrorKind {
    /// B avant A (ou égal : une plage vide bouclerait sans fin).
    BeforeA,
    /// B après la fin du fichier.
    AfterDuration,
    /// A dans les derniers `END_GUARD_US` : le seek de boucle y serait rabattu sous A (refus du repère A).
    TooCloseToEnd,
}

impl MarkerErrorKind {
    /// Le numéro du genre dans `Texts.marker-error` : 1 avant A, 2 hors durée, 3 A trop près de la fin.
    pub fn code(self) -> i32 {
        match self {
            MarkerErrorKind::BeforeA => 1,
            MarkerErrorKind::AfterDuration => 2,
            MarkerErrorKind::TooCloseToEnd => 3,
        }
    }
}

/// Le refus d'un repère, avec les temps que le message cite : le repère refusé (`b_us`, même pour A) et la
/// référence (A, ou la durée du fichier).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerError {
    pub kind: MarkerErrorKind,
    pub b_us: i64,
    pub ref_us: i64,
}

/// Pourquoi la saisie de la boîte « Aller à un temps » est refusée, avec une copie bornée de ce qui a été saisi
/// (le message la cite).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoError {
    pub kind: TimeError,
    pub input: String,
}

/// Ce que la boîte de saisie règle : un temps à atteindre ou le début des vidéos du dossier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GotoPurpose {
    Time,
    Intro,
}

#[derive(Debug, Clone, Copy)]
struct ClickSnapshot {
    at: Duration,
    /// La lecture avançait-elle avant le premier clic de la paire ?
    was_playing: bool,
}

#[derive(Debug, Clone)]
pub struct Model {
    table: ActionTable,
    screen: Screen,
    /// La lecture est voulue (faux : pause). Indépendant de la fin du flux.
    wants_playing: bool,
    ended: bool,
    position_us: i64,
    duration_us: i64,
    fullscreen: bool,
    /// Vue minimale (C90) : ni barre ni ligne d'état, la vidéo seule. Jamais retenue d'un lancement à l'autre.
    minimal: bool,
    /// Indicateur de débit montré ou non (2.16, C74). Jamais retenu d'un fichier à l'autre.
    bitrate_shown: bool,
    preferences_open: bool,
    shortcuts_open: bool,
    equalizer_open: bool,
    bar_focused: bool,
    control_focused: bool,
    capture_prompt_open: bool,
    seek_serial: u32,
    click: Option<ClickSnapshot>,
    /// Erreur affichée **par-dessus** la vidéo ouverte (2.4, C82) : le fichier reste ouvert, en pause.
    notice: Option<UserError>,
    pub rate: i32,
    pub requested_rate: i32,
    goto_open: bool,
    goto_error: Option<GotoError>,
    goto_purpose: GotoPurpose,
    intro_prefill: Option<u32>,
    /// Le temps de droite montre le temps restant (affichage de la session, jamais enregistré : 2.3).
    remaining: bool,
    /// Repères A et B de la boucle A-B (2.5) : propres au fichier, jamais enregistrés.
    marker_a_us: Option<i64>,
    marker_b_us: Option<i64>,
    marker_error: Option<MarkerError>,
    /// Boucle du fichier et action de fin (2.5) : réglages de session, jamais enregistrés.
    file_loop: bool,
    end_action: EndAction,
    /// Le choix de l'action de fin est ouvert en ligne sous la barre, avec sa sélection (maquette 3d).
    end_choice_open: bool,
    end_choice_index: usize,
    /// Volume de la session, en pour cent ; mémorisé dans les préférences à la fermeture ou après un court délai (2.13).
    volume: i32,
    /// Son coupé par la touche muet ; jamais enregistré d'un lancement à l'autre (2.13, #70).
    muted: bool,
    /// Liste de lecture du dossier ouvert, en mémoire seulement (S.7 vidéo, D20).
    playlist: PlaylistState,
    /// Chapitres du fichier courant (MP4 ou MKV, #76), triés par `start_us`, jamais enregistrés.
    chapters: Vec<Chapter>,
    chapters_gen: u64,
    chapters_open: bool,
    chapters_focused_index: usize,
    chapters_focused: bool,
}

impl Model {
    pub fn new(table: ActionTable) -> Model {
        Model {
            table,
            screen: Screen::Empty,
            wants_playing: false,
            ended: false,
            position_us: 0,
            duration_us: 0,
            fullscreen: false,
            minimal: false,
            bitrate_shown: false,
            preferences_open: false,
            shortcuts_open: false,
            equalizer_open: false,
            bar_focused: false,
            control_focused: false,
            capture_prompt_open: false,
            seek_serial: 0,
            click: None,
            notice: None,
            rate: 100,
            requested_rate: 100,
            goto_open: false,
            goto_error: None,
            goto_purpose: GotoPurpose::Time,
            intro_prefill: None,
            remaining: false,
            marker_a_us: None,
            marker_b_us: None,
            marker_error: None,
            file_loop: false,
            end_action: EndAction::Nothing,
            end_choice_open: false,
            end_choice_index: 0,
            volume: 100,
            muted: false,
            playlist: PlaylistState::new(),
            chapters: Vec::new(),
            chapters_gen: 0,
            chapters_open: false,
            chapters_focused_index: 0,
            chapters_focused: false,
        }
    }

    // --- Lecture de l'état ---------------------------------------------------------------------------------

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    pub fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }

    pub fn chapters_gen(&self) -> u64 {
        self.chapters_gen
    }

    pub fn chapters_open(&self) -> bool {
        self.chapters_open && !self.chapters.is_empty() && !self.minimal
    }

    pub fn chapters_focused_index(&self) -> usize {
        self.chapters_focused_index
    }

    pub fn set_chapters_focused(&mut self, focused: bool) {
        self.chapters_focused = focused;
    }

    pub fn current_chapter_index(&self) -> Option<usize> {
        if self.chapters.is_empty() {
            return None;
        }
        let after = self.chapters.partition_point(|c| c.start_us <= self.position_us);
        after.checked_sub(1)
    }

    pub fn pick_chapter_index(&mut self, index: usize) -> Vec<Effect> {
        self.chapters_focused_index = index.min(self.chapters.len().saturating_sub(1));
        self.jump_to_chapter(index)
    }

    /// Définit les chapitres du fichier ouvert (triés par `start_us`, dédupliqués sur `start_us`, filtrés sur la durée si connue).
    pub fn set_chapters(&mut self, mut chapters: Vec<Chapter>) {
        chapters.retain(|c| c.start_us >= 0 && (self.duration_us <= 0 || c.start_us <= self.duration_us));
        chapters.sort_by_key(|c| c.start_us);
        chapters.dedup_by_key(|c| c.start_us);
        self.chapters = chapters;
        self.chapters_gen = self.chapters_gen.wrapping_add(1);
        if self.chapters.is_empty() {
            self.chapters_open = false;
            self.chapters_focused_index = 0;
            self.chapters_focused = false;
        } else {
            self.chapters_focused_index = self.chapters_focused_index.min(self.chapters.len() - 1);
        }
    }

    pub fn has_video(&self) -> bool {
        self.screen == Screen::Video
    }

    /// La lecture avance : sert à l'anti-veille (C41). Faux en pause, à la fin du flux, sur erreur, sans fichier.
    pub fn is_playing(&self) -> bool {
        self.has_video() && self.wants_playing && !self.ended
    }

    pub fn is_ended(&self) -> bool {
        self.ended
    }

    pub fn position_us(&self) -> i64 {
        self.position_us
    }

    pub fn duration_us(&self) -> i64 {
        self.duration_us
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    /// La vue minimale est active (C90).
    pub fn is_minimal(&self) -> bool {
        self.minimal
    }

    /// Le retour à montrer pour une réponse de débit : aucun si l'indicateur est masqué (réponse tardive, C74).
    pub fn bitrate_message(&self, bps: Option<u32>) -> Option<OsdMessage> {
        self.bitrate_shown.then(|| OsdMessage::debit(bps))
    }

    /// L'indicateur de débit est montré (2.16, C74).
    pub fn is_bitrate_shown(&self) -> bool {
        self.bitrate_shown
    }

    /// Volume courant, de 0 à 100 pour cent (2.13).
    pub fn volume(&self) -> i32 {
        self.volume
    }

    /// Restaure le volume mémorisé au démarrage, borné à [0, 100] ; le son n'est jamais restauré coupé.
    pub fn restore_volume(&mut self, percent: i32) {
        self.volume = percent.clamp(0, 100);
        self.muted = false;
    }

    /// Son coupé par la touche muet (2.13, #70).
    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Liste de lecture en mémoire (S.7 vidéo).
    pub fn playlist(&self) -> &PlaylistState {
        &self.playlist
    }

    pub fn playlist_mut(&mut self) -> &mut PlaylistState {
        &mut self.playlist
    }

    /// Charge un dossier comme liste de lecture et active d'office « Fin : Fichier suivant » (modifiable ensuite).
    pub fn load_playlist(&mut self, folder_name: &str, names: Vec<String>, ignored_count: usize, truncated: bool) {
        self.playlist.load(folder_name, names, ignored_count, truncated);
        if !self.playlist.is_empty() {
            self.end_action = EndAction::NextFile;
        }
    }

    /// Bascule le mode aleatoire avec une graine fixe (tests deterministes) sans couper la lecture.
    pub fn toggle_playlist_shuffle_with_seed(&mut self, seed: u64) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        match self.playlist.toggle_shuffle_with_seed(seed) {
            Some(enabled) => vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled })],
            None => Vec::new(),
        }
    }

    pub fn set_playlist_focused(&mut self, focused: bool) {
        self.playlist.set_list_focused(focused);
    }

    /// Clic sur une ligne de la liste de lecture : la lance sans changer les autres états.
    pub fn pick_playlist_index(&mut self, index: usize) -> Vec<Effect> {
        if self.playlist.set_current(index) { vec![Effect::PlayPlaylistIndex(index)] } else { Vec::new() }
    }

    /// Numéro du dernier seek demandé (ou du fichier en cours) : le moteur le rend avec ses positions.
    pub fn seek_serial(&self) -> u32 {
        self.seek_serial
    }

    pub fn status(&self) -> Status {
        match &self.screen {
            Screen::Empty => Status::Empty,
            Screen::Opening => Status::Opening,
            Screen::Video if self.is_playing() => Status::Playing,
            Screen::Video if self.ended => Status::Ended,
            Screen::Video => Status::Paused,
            Screen::Error(_) => Status::Failed,
        }
    }

    pub fn error(&self) -> Option<&UserError> {
        match &self.screen {
            Screen::Error(error) => Some(error),
            _ => self.notice.as_ref(),
        }
    }

    /// Une erreur recouvre la vidéo ouverte (la zone vidéo est masquée, comme sous le panneau des préférences).
    pub fn notice_shown(&self) -> bool {
        self.notice.is_some()
    }

    /// Rien ne recouvre la vidéo : la souris et le clavier de lecture agissent (C40).
    pub fn video_interactive(&self) -> bool {
        self.has_video() && !self.preferences_open && self.notice.is_none()
    }

    pub fn table(&self) -> &ActionTable {
        &self.table
    }

    /// La boîte « Aller à un temps » est ouverte (dans la barre : la lecture continue).
    pub fn goto_open(&self) -> bool {
        self.goto_open
    }

    /// Le message de la dernière saisie refusée ; la boîte reste ouverte avec la saisie.
    pub fn goto_error(&self) -> Option<&GotoError> {
        self.goto_error.as_ref()
    }

    /// La boîte ouverte règle le début des vidéos du dossier (sinon, un temps à atteindre).
    pub fn goto_is_intro(&self) -> bool {
        self.goto_open && self.goto_purpose == GotoPurpose::Intro
    }

    /// La saisie à préremplir dans la boîte du début : le début retenu, en `mm:ss`, ou vide.
    pub fn goto_prefill(&self) -> String {
        if !self.goto_is_intro() {
            return String::new();
        }
        self.intro_prefill.map_or_else(String::new, |secs| format_time(i64::from(secs) * 1_000_000))
    }

    /// Le temps de droite est le temps restant.
    pub fn remaining(&self) -> bool {
        self.remaining
    }

    /// Repère A de la boucle A-B, en microsecondes (`None` : pas posé).
    pub fn marker_a_us(&self) -> Option<i64> {
        self.marker_a_us
    }

    /// Repère B de la boucle A-B, en microsecondes (`None` : pas posé).
    pub fn marker_b_us(&self) -> Option<i64> {
        self.marker_b_us
    }

    /// Le message du dernier repère B refusé (C58) ; les repères n'ont pas changé.
    pub fn marker_error(&self) -> Option<&MarkerError> {
        self.marker_error.as_ref()
    }

    /// La boucle du fichier est active (C59).
    pub fn file_loop(&self) -> bool {
        self.file_loop
    }

    /// L'action choisie pour la fin de la lecture (C60).
    pub fn end_action(&self) -> EndAction {
        self.end_action
    }

    /// Le choix de l'action de fin est ouvert en ligne sous la barre (maquette 3d).
    pub fn end_choice_open(&self) -> bool {
        self.end_choice_open
    }

    /// L'option sélectionnée dans le choix ouvert (rang dans `EndAction::ALL`).
    pub fn end_choice_index(&self) -> usize {
        self.end_choice_index
    }

    /// Le temps de droite de la barre : la durée, ou « -mm:ss » en mode temps restant (C80).
    pub fn right_time_text(&self) -> String {
        right_time_text(self.position_us, self.duration_us, self.remaining)
    }

    /// Le panneau des préférences remplace la zone vidéo (maquette, choix 5) : tant qu'il est ouvert, la souris
    /// et le clavier de lecture n'ont aucun effet (C40).
    pub fn preferences_open(&self) -> bool {
        self.preferences_open
    }

    pub fn shortcuts_open(&self) -> bool {
        self.shortcuts_open
    }

    /// Marque le panneau des raccourcis comme fermé (bouton Fermer ou fenêtre indisponible).
    pub fn close_shortcuts(&mut self) {
        self.shortcuts_open = false;
    }

    pub fn equalizer_open(&self) -> bool {
        self.equalizer_open
    }

    /// Marque la fenêtre de l'égaliseur comme fermée (bouton Fermer ou fenêtre indisponible).
    pub fn close_equalizer(&mut self) {
        self.equalizer_open = false;
    }

    /// Un contrôle de la barre du plein écran a (ou n'a plus) le focus clavier : Tab y parcourt alors ses contrôles
    /// au lieu d'y entrer (C21, C37).
    pub fn set_bar_focused(&mut self, focused: bool) {
        self.bar_focused = focused;
    }

    /// Un menu, une liste ou un champ de saisie a le focus clavier : ↑ et ↓ lui appartiennent.
    pub fn set_control_focused(&mut self, focused: bool) {
        self.control_focused = focused;
    }

    /// Indique si l'ecran de choix du dossier de capture est ouvert : Echap l'annule sans quitter le plein ecran.
    pub fn set_capture_prompt_open(&mut self, open: bool) {
        self.capture_prompt_open = open;
    }

    /// Vrai quand l'ecran de choix est affiche : il est modal (les preferences le masquent).
    pub fn is_capture_prompt_shown(&self) -> bool {
        self.context().capture_prompt_shown
    }

    /// Entrer ou sortir du plein écran : la barre n'a plus le focus (elle est masquée ou pas encore montrée).
    fn set_fullscreen(&mut self, on: bool) {
        if on {
            // La barre du plein écran n'a pas de champ de saisie (hors cadrage de 2.3) ni de choix de fin.
            self.close_goto();
            self.end_choice_open = false;
        }
        self.fullscreen = on;
        self.bar_focused = false;
    }

    fn context(&self) -> ContextState {
        let playlist_visible = self.playlist.is_open() && !self.fullscreen && !self.minimal && !self.preferences_open;
        let chapters_visible = self.chapters_open() && !self.minimal && !self.preferences_open;
        ContextState {
            shortcuts_shown: self.shortcuts_open,
            equalizer_shown: self.equalizer_open,
            equalizer_band_focused: false,
            properties_shown: false,
            preferences_shown: self.preferences_open,
            error_shown: self.error().is_some(),
            goto_shown: self.goto_open,
            end_choice_shown: self.end_choice_open,
            playlist_shown: playlist_visible,
            playlist_focused: playlist_visible && self.playlist.is_list_focused(),
            chapters_shown: chapters_visible,
            chapters_focused: chapters_visible && self.chapters_focused,
            capture_prompt_shown: self.capture_prompt_open && !self.preferences_open,
            fullscreen: self.fullscreen,
            bar_focused: self.bar_focused,
            minimal: self.minimal,
            control_focused: self.control_focused,
        }
    }

    // --- Entrées : un seul chemin ----------------------------------------------------------------------------

    /// Une touche ou un geste. La table seule le traduit en action ; une entrée non liée ne fait rien. `now` est
    /// la durée écoulée depuis l'origine de l'horloge de l'appelant (double clic).
    pub fn handle(&mut self, input: Input, now: Duration) -> Vec<Effect> {
        self.handle_key(input, false, now)
    }

    /// Comme [`Model::handle`], avec l'indicateur de répétition clavier (`event.repeat` de Slint) :
    /// une répétition ignore `ToggleMute` afin qu'un appui maintenu sur `M` n'alterne pas le son.
    pub fn handle_key(&mut self, input: Input, repeat: bool, now: Duration) -> Vec<Effect> {
        // Le clic droit ouvre le menu sur tout écran (accueil, ouverture, erreur) : il ne suit pas la règle C40.
        if let Input::Gesture(gesture, _) = input
            && gesture != Gesture::RightClick
        {
            // C40 : la souris sur la zone n'agit que sur une vidéo ouverte, sans panneau par-dessus.
            if !self.video_interactive() {
                return Vec::new();
            }
            self.note_click(gesture, now);
        }
        let Some(action) = self.table.resolve(input, self.context()) else { return Vec::new() };
        if repeat
            && matches!(
                action,
                ActionId::ToggleMute
                    | ActionId::TogglePlaylist
                    | ActionId::TogglePlaylistShuffle
                    | ActionId::ToggleChapters
                    | ActionId::CaptureImage
                    | ActionId::CopyImage
            )
        {
            return Vec::new();
        }
        let before_double_click = match input {
            Input::Gesture(Gesture::DoubleClick, _) => self.click.take().map(|click| click.was_playing),
            _ => None,
        };
        let mut effects = self.perform(action);
        if let Some(was_playing) = before_double_click {
            effects.extend(self.restore_playback(was_playing));
        }
        effects
    }

    /// Vrai si la table lie `input` dans l'état courant (la fenêtre accepte alors l'événement ; sinon il remonte).
    pub fn is_bound(&self, input: Input) -> bool {
        self.table.resolve(input, self.context()).is_some()
    }

    /// Seek demandé par le curseur de position (clic ou glisser-relâcher) : même chemin que les flèches et la molette.
    pub fn seek_absolute(&mut self, target_us: i64) -> Vec<Effect> {
        self.seek_to(target_us)
    }

    /// Vitesse demandée (bouton, touches), ramenée à 25 - 400 % : l'OSD dit « limite » quand elle l'a été. Sans vidéo
    /// courante, ou sous un panneau, elle ne fait rien.
    pub fn set_rate(&mut self, requested: i32) -> Vec<Effect> {
        if !self.has_video() || self.preferences_open || self.notice.is_some() {
            return Vec::new();
        }
        self.rate = requested.clamp(25, 400);
        self.requested_rate = self.rate;
        vec![
            Effect::Rate(self.rate),
            Effect::Osd(OsdMessage::Rate { percent: self.rate, bounded: self.rate != requested }),
        ]
    }

    /// Le moteur a ramené la vitesse à `percent` parce que le décodeur ne tient pas `requested` (C72). La vitesse
    /// affichée devient celle que le moteur applique, quel que soit le seek en cours. Un avis qui porte une autre
    /// demande que l'actuelle est périmé : l'utilisateur a changé la vitesse depuis, le moteur a reçu ou va recevoir
    /// la nouvelle demande, et l'avis ne dit plus rien de vrai.
    pub fn limited(&mut self, percent: i32, requested: i32) -> Vec<Effect> {
        if !self.has_video() || requested != self.requested_rate {
            return Vec::new();
        }
        self.rate = percent.clamp(25, 400);
        vec![Effect::Osd(OsdMessage::Limited { percent: self.rate, requested })]
    }

    /// L'unique exécution d'une action, quelle que soit son origine (touche, geste, bouton).
    pub fn perform(&mut self, action: ActionId) -> Vec<Effect> {
        match action {
            ActionId::Faster | ActionId::Slower => {
                let steps = [25, 50, 75, 100, 125, 150, 200, 300, 400];
                let next = if action == ActionId::Faster {
                    steps.into_iter().find(|&v| v > self.requested_rate).unwrap_or(401)
                } else {
                    steps.into_iter().rev().find(|&v| v < self.requested_rate).unwrap_or(24)
                };
                self.set_rate(next)
            }
            ActionId::NormalRate => self.set_rate(100),
            ActionId::Open => vec![Effect::OpenDialog],
            ActionId::PlayPause => self.play_pause(),
            ActionId::Back => self.seek_by(-STEP_US),
            ActionId::Forward => self.seek_by(STEP_US),
            ActionId::BackMedium => self.seek_by(-MEDIUM_STEP_US),
            ActionId::ForwardMedium => self.seek_by(MEDIUM_STEP_US),
            ActionId::BackLong => self.seek_by(-LONG_STEP_US),
            ActionId::ForwardLong => self.seek_by(LONG_STEP_US),
            ActionId::GotoTime => self.open_goto(),
            ActionId::CloseGoto => {
                self.close_goto();
                Vec::new()
            }
            ActionId::ToggleRemaining => {
                self.remaining = !self.remaining;
                Vec::new()
            }
            ActionId::StepFrame => self.step_frame(),
            ActionId::Start => self.seek_to(0),
            ActionId::End => self.seek_to(self.last_target()),
            ActionId::ToggleFullscreen => {
                if self.video_interactive() {
                    self.set_fullscreen(!self.fullscreen);
                    vec![Effect::SetFullscreen(self.fullscreen)]
                } else {
                    Vec::new()
                }
            }
            ActionId::ExitFullscreen => {
                if self.fullscreen {
                    self.set_fullscreen(false);
                    vec![Effect::SetFullscreen(false)]
                } else {
                    Vec::new()
                }
            }
            ActionId::Preferences => self.open_preferences(),
            ActionId::ClosePreferences => {
                self.preferences_open = false;
                Vec::new()
            }
            ActionId::DismissError => {
                if self.notice.take().is_none() && self.error().is_some() {
                    self.screen = Screen::Empty;
                }
                Vec::new()
            }
            ActionId::FocusBar => {
                if self.fullscreen {
                    vec![Effect::FocusBar]
                } else {
                    Vec::new()
                }
            }
            ActionId::NextFile => self.on_video(Effect::NextFile),
            ActionId::PreviousFile => self.on_video(Effect::PreviousFile),
            ActionId::NextChapter => self.next_chapter(),
            ActionId::PreviousChapter => self.previous_chapter(),
            ActionId::ToggleChapters => {
                if self.video_interactive() && !self.chapters.is_empty() && !self.minimal {
                    if self.chapters_open {
                        self.chapters_open = false;
                        self.chapters_focused = false;
                        vec![Effect::FocusWindow]
                    } else {
                        self.playlist.close_panel();
                        self.chapters_open = true;
                        self.chapters_focused_index = self.current_chapter_index().unwrap_or(0);
                        vec![Effect::FocusChapters]
                    }
                } else {
                    Vec::new()
                }
            }
            ActionId::CloseChapters => {
                if self.chapters_open {
                    self.chapters_open = false;
                    self.chapters_focused = false;
                    vec![Effect::FocusWindow]
                } else {
                    Vec::new()
                }
            }
            ActionId::ChaptersUp => {
                self.chapters_focused_index = self.chapters_focused_index.saturating_sub(1);
                Vec::new()
            }
            ActionId::ChaptersDown => {
                if !self.chapters.is_empty() {
                    self.chapters_focused_index = (self.chapters_focused_index + 1).min(self.chapters.len() - 1);
                }
                Vec::new()
            }
            ActionId::ChaptersFirst => {
                self.chapters_focused_index = 0;
                Vec::new()
            }
            ActionId::ChaptersLast => {
                self.chapters_focused_index = self.chapters.len().saturating_sub(1);
                Vec::new()
            }
            ActionId::ChaptersPlay => {
                if self.chapters_open && !self.chapters.is_empty() {
                    self.jump_to_chapter(self.chapters_focused_index)
                } else {
                    Vec::new()
                }
            }
            ActionId::OpenLocation => self.on_video(Effect::OpenLocation),
            ActionId::CloseFile => self.on_video(Effect::CloseFile),
            ActionId::ToggleAlwaysOnTop => vec![Effect::ToggleAlwaysOnTop],
            ActionId::NextAudioTrack => self.on_video(Effect::NextAudioTrack),
            ActionId::AudioDelayMinus => self.on_video(Effect::AudioDelayMinus),
            ActionId::AudioDelayPlus => self.on_video(Effect::AudioDelayPlus),
            ActionId::AudioDelayReset => self.on_video(Effect::AudioDelayReset),
            ActionId::OpenExternalAudio => self.on_video(Effect::OpenExternalAudioDialog),
            ActionId::NextSubtitleTrack => self.on_video(Effect::NextSubtitleTrack),
            ActionId::OpenSubtitles => self.on_video(Effect::OpenSubtitleDialog),
            ActionId::ToggleMinimal => {
                // On y entre sur une vidéo, hors panneau ; on en sort toujours (l'erreur n'est jamais cachée).
                if self.minimal {
                    self.minimal = false;
                } else if self.has_video() && !self.preferences_open {
                    self.minimal = true;
                    self.chapters_open = false;
                    self.chapters_focused = false;
                }
                Vec::new()
            }
            ActionId::ToggleBitrate => {
                if self.video_interactive() {
                    self.bitrate_shown = !self.bitrate_shown;
                    vec![Effect::ToggleBitrate(self.bitrate_shown)]
                } else {
                    Vec::new()
                }
            }
            ActionId::VolumeUp => self.change_volume(VOLUME_STEP),
            ActionId::VolumeDown => self.change_volume(-VOLUME_STEP),
            ActionId::ToggleMute => self.toggle_mute(),
            ActionId::ExitMinimal => {
                self.minimal = false;
                Vec::new()
            }
            ActionId::SetMarkerA => self.set_marker_a_at(self.position_us),
            ActionId::SetMarkerB => self.set_marker_b_at(self.position_us),
            ActionId::ClearMarkers => {
                self.marker_a_us = None;
                self.marker_b_us = None;
                self.marker_error = None;
                Vec::new()
            }
            ActionId::ToggleFileLoop => {
                if self.video_interactive() {
                    self.file_loop = !self.file_loop;
                }
                Vec::new()
            }
            ActionId::CycleEndAction => {
                if self.video_interactive() {
                    self.end_action = self.end_action.next();
                }
                Vec::new()
            }
            ActionId::OpenEndChoice => {
                self.open_end_choice();
                Vec::new()
            }
            ActionId::EndChoiceLeft => {
                if self.end_choice_open {
                    self.end_choice_index = (self.end_choice_index + 3) % 4;
                }
                Vec::new()
            }
            ActionId::EndChoiceRight => {
                if self.end_choice_open {
                    self.end_choice_index = (self.end_choice_index + 1) % 4;
                }
                Vec::new()
            }
            ActionId::EndChoiceConfirm => self.pick_end_choice(self.end_choice_index),
            ActionId::CloseEndChoice => {
                self.end_choice_open = false;
                Vec::new()
            }
            ActionId::OpenFolder => vec![Effect::OpenFolderDialog],
            ActionId::TogglePlaylist => {
                if self.playlist.is_empty() {
                    Vec::new()
                } else if self.playlist.toggle_open() {
                    self.chapters_open = false;
                    self.chapters_focused = false;
                    vec![Effect::FocusPlaylist]
                } else {
                    vec![Effect::FocusWindow]
                }
            }
            ActionId::TogglePlaylistShuffle => {
                if !self.video_interactive() {
                    Vec::new()
                } else if let Some(enabled) = self.playlist.toggle_shuffle() {
                    vec![Effect::Osd(OsdMessage::PlaylistShuffle { enabled })]
                } else {
                    Vec::new()
                }
            }
            ActionId::OpenContextMenu => vec![Effect::OpenContextMenu],
            ActionId::Shortcuts => {
                // La vidéo continue derrière, sans pause.
                self.shortcuts_open = !self.shortcuts_open;
                vec![Effect::SetShortcutsOpen(self.shortcuts_open)]
            }
            ActionId::CloseShortcuts => {
                if self.shortcuts_open {
                    self.shortcuts_open = false;
                    vec![Effect::SetShortcutsOpen(false)]
                } else {
                    Vec::new()
                }
            }
            ActionId::Equalizer => {
                self.equalizer_open = !self.equalizer_open;
                vec![Effect::SetEqualizerOpen(self.equalizer_open)]
            }
            // La fenêtre Égaliseur les applique elle-même à la bande qui a le focus.
            ActionId::EqualizerBandUp
            | ActionId::EqualizerBandDown
            | ActionId::EqualizerBandUpMore
            | ActionId::EqualizerBandDownMore
            | ActionId::EqualizerBandZero => Vec::new(),
            ActionId::CloseEqualizer => {
                if std::mem::take(&mut self.equalizer_open) {
                    vec![Effect::SetEqualizerOpen(false)]
                } else {
                    Vec::new()
                }
            }
            ActionId::ClosePlaylist => {
                if self.playlist.close_panel() {
                    vec![Effect::FocusWindow]
                } else {
                    Vec::new()
                }
            }
            ActionId::PlaylistUp => {
                self.playlist.focus_up();
                Vec::new()
            }
            ActionId::PlaylistDown => {
                self.playlist.focus_down();
                Vec::new()
            }
            ActionId::PlaylistFirst => {
                self.playlist.focus_first();
                Vec::new()
            }
            ActionId::PlaylistLast => {
                self.playlist.focus_last();
                Vec::new()
            }
            ActionId::PlaylistPlay => {
                let index = self.playlist.focused_index();
                self.pick_playlist_index(index)
            }
            ActionId::Properties => vec![Effect::OpenProperties],
            ActionId::WindowScale25 => self.on_video(Effect::ScaleWindow(25)),
            ActionId::WindowScale50 => self.on_video(Effect::ScaleWindow(50)),
            ActionId::WindowScale100 => self.on_video(Effect::ScaleWindow(100)),
            ActionId::WindowScale150 => self.on_video(Effect::ScaleWindow(150)),
            ActionId::WindowScale200 => self.on_video(Effect::ScaleWindow(200)),
            ActionId::CaptureImage => self.on_video(Effect::CaptureImage),
            ActionId::CopyImage => self.on_video(Effect::CopyImage),
            ActionId::CancelCapturePrompt => {
                if self.capture_prompt_open {
                    self.capture_prompt_open = false;
                    vec![Effect::CancelCapturePrompt]
                } else {
                    Vec::new()
                }
            }
            ActionId::CycleCapturePromptFocus => {
                if self.capture_prompt_open {
                    vec![Effect::CycleCapturePromptFocus]
                } else {
                    Vec::new()
                }
            }
            ActionId::CloseProperties => Vec::new(),
        }
    }

    /// Une action qui porte sur le fichier affiché : sans fichier ouvert, ou sous un panneau, elle ne fait rien.
    fn on_video(&self, effect: Effect) -> Vec<Effect> {
        if self.video_interactive() { vec![effect] } else { Vec::new() }
    }

    // --- Événements venus du moteur de lecture -----------------------------------------------------------------

    /// Un fichier est donné au moteur : analyse puis démarrage.
    pub fn opening(&mut self) -> Vec<Effect> {
        self.chapters_open = false;
        self.chapters_focused = false;
        self.chapters_focused_index = 0;
        self.rate = 100;
        self.requested_rate = 100;
        self.preferences_open = false;
        let leave = self.reset_for_new_file();
        self.screen = Screen::Opening;
        leave
    }

    /// La première image est affichée : la lecture commence. `duration_us` vient de la sonde (revalidée).
    pub fn started(&mut self, duration_us: i64) {
        self.started_at(duration_us, 0);
    }

    /// Comme [`started`](Self::started), pour un fichier ouvert à `start_us` (reprise) : quitté avant la première
    /// position annoncée, c'est celle-là qui est gardée.
    pub fn started_at(&mut self, duration_us: i64, start_us: i64) {
        self.screen = Screen::Video;
        self.duration_us = duration_us.max(0);
        self.wants_playing = true;
        self.ended = false;
        self.position_us = start_us.clamp(0, self.duration_us);
    }

    /// Position annoncée par le moteur après le seek `serial` : ignorée si elle précède le dernier seek demandé.
    /// La boucle A-B y reprend à A dès que B est atteint (C57) : le seek émis est une nouvelle demande, les
    /// positions de l'époque précédente sont ignorées.
    pub fn position(&mut self, position_us: i64, serial: u32) -> Vec<Effect> {
        if serial >= self.seek_serial {
            self.position_us = position_us.clamp(0, self.duration_us.max(0));
        }
        if let (Some(a), Some(b)) = (self.marker_a_us, self.marker_b_us)
            && self.position_us >= b
            && self.video_interactive()
        {
            return self.seek_to(a);
        }
        Vec::new()
    }

    /// Fin du flux (`Eos`). Une boucle A-B reprend à A (C57) ; la boucle du fichier reprend à 0 (C59) ; sinon l'action de fin choisie s'exécute
    /// (C60) : fichier suivant, fermer, quitter. Sans action, la lecture reste terminée.
    pub fn ended(&mut self) -> Vec<Effect> {
        if !self.has_video() {
            return Vec::new();
        }
        // Le moteur annonce la position tous les `POSITION_STEP_US` : un B proche de la fin peut n'être jamais
        // annoncé avant `Eos`. Avec les deux repères posés la fin de flux vaut l'atteinte de B (C57), avant la
        // boucle du fichier et sans action de fin.
        let restart_at = match (self.marker_a_us, self.marker_b_us) {
            (Some(a), Some(_)) => Some(a),
            _ if self.file_loop => Some(0),
            _ => None,
        };
        if let Some(target_us) = restart_at
            && self.video_interactive()
        {
            let mut effects = self.seek_to(target_us);
            if self.wants_playing {
                effects.push(Effect::Resume);
            }
            return effects;
        }
        self.ended = true;
        self.position_us = self.duration_us;
        match self.end_action {
            EndAction::Nothing => Vec::new(),
            EndAction::NextFile => vec![Effect::NextFile],
            EndAction::CloseFile => vec![Effect::CloseFile],
            EndAction::Quit => vec![Effect::Quit],
        }
    }

    /// Une erreur lisible remplace la vidéo ; le plein écran est quitté pour que l'erreur se voie (C8 à C13).
    pub fn failed(&mut self, error: UserError) -> Vec<Effect> {
        let leave = self.reset_for_new_file();
        self.screen = Screen::Error(error);
        leave
    }

    /// Une erreur qui ne vient pas du moteur (dossier illisible, emplacement impossible : 2.4, C82, C83). Avec une
    /// vidéo ouverte elle s'affiche **par-dessus**, la lecture en pause et le fichier gardé (Échap la ferme, la
    /// lecture ne reprend pas toute seule) ; sans vidéo c'est l'erreur ordinaire. Le plein écran est quitté pour que
    /// l'erreur se voie.
    pub fn report(&mut self, error: UserError) -> Vec<Effect> {
        if !self.has_video() {
            return self.failed(error);
        }
        let mut effects = Vec::new();
        if self.fullscreen {
            self.set_fullscreen(false);
            effects.push(Effect::SetFullscreen(false));
        }
        if self.wants_playing && !self.ended {
            self.wants_playing = false;
            effects.push(Effect::Pause);
        }
        self.close_goto();
        self.end_choice_open = false;
        self.notice = Some(error);
        effects
    }

    /// Plus de fichier (fermeture).
    pub fn closed(&mut self) -> Vec<Effect> {
        self.minimal = false;
        self.bitrate_shown = false;
        self.playlist.clear();
        let leave = self.reset_for_new_file();
        self.screen = Screen::Empty;
        leave
    }

    fn reset_for_new_file(&mut self) -> Vec<Effect> {
        self.notice = None;
        self.close_goto();
        self.end_choice_open = false;
        // Les repères sont au fichier ; la boucle du fichier et l'action de fin sont à la session (jamais enregistrées).
        self.marker_a_us = None;
        self.marker_b_us = None;
        self.marker_error = None;
        self.chapters.clear();
        self.chapters_gen = self.chapters_gen.wrapping_add(1);
        self.chapters_open = false;
        self.chapters_focused_index = 0;
        self.chapters_focused = false;
        self.wants_playing = false;
        self.ended = false;
        self.position_us = 0;
        self.duration_us = 0;
        self.click = None;
        self.seek_serial = self.seek_serial.wrapping_add(1);
        let was_fullscreen = self.fullscreen;
        self.set_fullscreen(false);
        if was_fullscreen { vec![Effect::SetFullscreen(false)] } else { Vec::new() }
    }

    // --- Détail des actions ------------------------------------------------------------------------------------

    /// Ouvre le panneau : le plein écran est quitté, la lecture est mise en pause (et le reste à la fermeture :
    /// l'utilisateur la relance), la fenêtre vidéo est masquée par le programme.
    fn open_preferences(&mut self) -> Vec<Effect> {
        if self.preferences_open {
            return Vec::new();
        }
        let mut effects = Vec::new();
        self.close_goto();
        self.end_choice_open = false;
        if self.fullscreen {
            self.set_fullscreen(false);
            effects.push(Effect::SetFullscreen(false));
        }
        if self.has_video() && self.wants_playing && !self.ended {
            self.wants_playing = false;
            effects.push(Effect::Pause);
        }
        self.preferences_open = true;
        effects.push(Effect::OpenPreferences);
        effects
    }

    /// Ouvre la boîte « Aller à un temps » dans la barre, sans toucher à la lecture. Sans vidéo, avec les préférences
    /// ouvertes ou en plein écran (la barre du plein écran n'a pas de champ), elle ne s'ouvre pas.
    fn open_goto(&mut self) -> Vec<Effect> {
        if self.has_video() && !self.preferences_open && !self.fullscreen && self.notice.is_none() {
            self.end_choice_open = false;
            self.goto_purpose = GotoPurpose::Time;
            self.intro_prefill = None;
            self.goto_open = true;
        }
        Vec::new()
    }

    /// Ouvre la boîte de saisie du début des vidéos d'un dossier, préremplie du début retenu (`retained`). En plein
    /// écran, le plein écran est quitté d'abord pour que la barre et sa boîte se voient ; la lecture continue.
    pub fn open_intro_input(&mut self, retained: Option<u32>) -> Vec<Effect> {
        if !self.has_video() || self.preferences_open || self.notice.is_some() {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if self.fullscreen {
            self.set_fullscreen(false);
            effects.push(Effect::SetFullscreen(false));
        }
        self.end_choice_open = false;
        self.close_goto();
        self.goto_open = true;
        self.goto_purpose = GotoPurpose::Intro;
        self.intro_prefill = retained;
        effects
    }

    fn close_goto(&mut self) {
        self.goto_open = false;
        self.goto_error = None;
        self.goto_purpose = GotoPurpose::Time;
        self.intro_prefill = None;
    }

    /// Pose le repère A à `at_us` (la position courante par l'action). Sans vidéo interactive, rien ne se passe.
    /// Un B devenu antérieur ou égal est retiré : la plage ne peut pas s'inverser. Refusé avec un message dans les
    /// derniers `END_GUARD_US` du fichier : le seek de retour à A y serait borné sous A.
    pub fn set_marker_a_at(&mut self, at_us: i64) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        if at_us > self.last_target() {
            self.marker_error =
                Some(MarkerError { kind: MarkerErrorKind::TooCloseToEnd, b_us: at_us, ref_us: self.duration_us });
            return Vec::new();
        }
        self.marker_a_us = Some(at_us);
        self.marker_error = None;
        if self.marker_b_us.is_some_and(|b| b <= at_us) {
            self.marker_b_us = None;
        }
        Vec::new()
    }

    /// Pose le repère B à `at_us` (la position courante par l'action). Refusé avec un message s'il n'est pas
    /// strictement après A et dans la durée (C58) ; les repères restent alors inchangés.
    pub fn set_marker_b_at(&mut self, at_us: i64) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        if let Some(a) = self.marker_a_us
            && at_us <= a
        {
            self.marker_error = Some(MarkerError { kind: MarkerErrorKind::BeforeA, b_us: at_us, ref_us: a });
            return Vec::new();
        }
        if at_us > self.duration_us {
            self.marker_error =
                Some(MarkerError { kind: MarkerErrorKind::AfterDuration, b_us: at_us, ref_us: self.duration_us });
            return Vec::new();
        }
        self.marker_b_us = Some(at_us);
        self.marker_error = None;
        Vec::new()
    }

    /// Ouvre le choix de l'action de fin en ligne sous la barre (maquette 3d), sur l'action courante. Comme la
    /// boîte « Aller à un temps » : pas en plein écran, pas sous un panneau, et les deux ne coexistent pas.
    fn open_end_choice(&mut self) {
        if self.has_video() && !self.preferences_open && !self.fullscreen && self.notice.is_none() {
            self.close_goto();
            self.end_choice_open = true;
            self.end_choice_index = usize::try_from(self.end_action.code()).unwrap_or(0);
        }
    }

    /// Applique l'option `index` du choix de fin et ferme la rangée (clic ou Entrée). Une option hors liste ne
    /// change rien.
    pub fn pick_end_choice(&mut self, index: usize) -> Vec<Effect> {
        if let Some(action) = EndAction::from_code(i32::try_from(index).unwrap_or(i32::MAX)) {
            self.end_action = action;
        }
        self.end_choice_open = false;
        Vec::new()
    }

    /// Valide la saisie de la boîte : un temps accepté ferme la boîte et se place comme un seek de la barre (C78) ;
    /// un temps refusé garde la boîte ouverte avec un message, sans seek ni pause (C79).
    pub fn submit_goto(&mut self, text: &str) -> Vec<Effect> {
        if !self.goto_open {
            return Vec::new();
        }
        if self.goto_purpose == GotoPurpose::Intro {
            return match parse_intro_seconds(text) {
                Ok(secs) => {
                    self.close_goto();
                    vec![Effect::SetIntro(secs)]
                }
                Err(kind) => {
                    self.goto_error = Some(GotoError { kind, input: echo_of(text) });
                    Vec::new()
                }
            };
        }
        match parse_time(text, self.duration_us) {
            Ok(target_us) => {
                self.close_goto();
                self.seek_to(target_us)
            }
            Err(kind) => {
                self.goto_error = Some(GotoError { kind, input: echo_of(text) });
                Vec::new()
            }
        }
    }

    fn play_pause(&mut self) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        if self.ended {
            // Relecture depuis le début.
            self.ended = false;
            self.wants_playing = true;
            let mut effects = self.seek_to(0);
            effects.push(Effect::Resume);
            return effects;
        }
        self.wants_playing = !self.wants_playing;
        vec![if self.wants_playing { Effect::Resume } else { Effect::Pause }]
    }

    /// Image suivante (sous-lot 2.9, C66 à C68) : met en pause si la lecture avançait, puis demande une image. Sur la
    /// dernière image (`ended`), rien ne change et aucune erreur n'est affichée (C67).
    fn step_frame(&mut self) -> Vec<Effect> {
        if !self.video_interactive() || self.ended {
            return Vec::new();
        }
        self.wants_playing = false;
        vec![Effect::StepFrame]
    }

    fn seek_by(&mut self, delta_us: i64) -> Vec<Effect> {
        // Base : la dernière cible demandée (la position suit le seek tout de suite), donc les crans s'additionnent.
        let mut effects = self.seek_to(self.position_us.saturating_add(delta_us));
        // Le retour à l'écran dit le pas demandé, pas la distance parcourue (borné au début ou à la fin du fichier).
        if !effects.is_empty()
            && let Some(message) = OsdMessage::skip(delta_us)
        {
            effects.push(Effect::Osd(message));
        }
        effects
    }

    /// Chapitre suivant (PageDown / Alt+Right, #76) : sans chapitre ou déjà au dernier, rien ne se passe.
    fn next_chapter(&mut self) -> Vec<Effect> {
        if !self.video_interactive() || self.chapters.is_empty() {
            return Vec::new();
        }
        let next = self.chapters.partition_point(|c| c.start_us <= self.position_us);
        if next >= self.chapters.len() {
            return Vec::new();
        }
        self.jump_to_chapter(next)
    }

    /// Chapitre précédent (PageUp / Alt+Left, #76) : au-delà de `CHAPTER_PREV_THRESHOLD_US` (3 s) dans le chapitre
    /// courant, revient au début de ce chapitre ; sinon va au chapitre précédent (ou début du premier).
    /// Avant le premier chapitre (`position_us < chapters[0].start_us`), ne fait rien (n'avance jamais).
    fn previous_chapter(&mut self) -> Vec<Effect> {
        if !self.video_interactive() || self.chapters.is_empty() {
            return Vec::new();
        }
        let after = self.chapters.partition_point(|c| c.start_us <= self.position_us);
        if after == 0 {
            return Vec::new();
        }
        let cur = after - 1;
        let cur_start = self.chapters[cur].start_us;
        let target = if self.position_us >= cur_start.saturating_add(CHAPTER_PREV_THRESHOLD_US) {
            cur
        } else {
            cur.saturating_sub(1)
        };
        self.jump_to_chapter(target)
    }

    fn jump_to_chapter(&mut self, index: usize) -> Vec<Effect> {
        let Some(chapter) = self.chapters.get(index) else {
            return Vec::new();
        };
        let target_us = chapter.start_us;
        let title = chapter.title.clone();
        let total = u16::try_from(self.chapters.len()).unwrap_or(u16::MAX);
        let display_index = u16::try_from(index + 1).unwrap_or(u16::MAX);
        let mut effects = self.seek_to(target_us);
        if !effects.is_empty() {
            effects.push(Effect::Osd(OsdMessage::Chapter { index: display_index, total, title }));
        }
        effects
    }

    /// Volume borné à [0, 100] : l'OSD dit la valeur retenue, y compris à la borne. Si le son était coupé,
    /// le réglage le rétablit au volume demandé. Sans vidéo ou sous un panneau, rien ne change.
    /// Le modèle ignore les pistes audio : le moteur seul décide de lancer le fils son.
    fn change_volume(&mut self, delta: i32) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        self.muted = false;
        self.volume = (self.volume + delta).clamp(0, 100);
        vec![Effect::Volume(self.volume), Effect::Osd(OsdMessage::Volume { percent: self.volume })]
    }

    /// Coupe le son (volume envoyé à 0, OSD « Muet ») ou rétablit le volume mémorisé (2.13, #70).
    /// Sans vidéo ou sous un panneau, rien ne change.
    fn toggle_mute(&mut self) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        self.muted = !self.muted;
        if self.muted {
            vec![Effect::Volume(0), Effect::Osd(OsdMessage::Muted)]
        } else {
            vec![Effect::Volume(self.volume), Effect::Osd(OsdMessage::Volume { percent: self.volume })]
        }
    }

    fn seek_to(&mut self, target_us: i64) -> Vec<Effect> {
        if !self.video_interactive() {
            return Vec::new();
        }
        let target_us = target_us.clamp(0, self.last_target());
        self.position_us = target_us;
        self.ended = false;
        self.seek_serial = self.seek_serial.wrapping_add(1);
        vec![Effect::Seek { target_us, serial: self.seek_serial }]
    }

    fn last_target(&self) -> i64 {
        (self.duration_us - END_GUARD_US).max(0)
    }

    /// Mémorise l'état de lecture d'avant le premier clic d'une paire, pour que le double clic le rétablisse.
    fn note_click(&mut self, gesture: Gesture, now: Duration) {
        if gesture != Gesture::Click {
            return;
        }
        let in_pair = self.click.is_some_and(|click| now.saturating_sub(click.at) <= DOUBLE_CLICK_WINDOW);
        if !in_pair {
            self.click = Some(ClickSnapshot { at: now, was_playing: self.wants_playing });
        }
    }

    /// Après un double clic : l'état lecture ou pause redevient celui d'avant le premier clic (C40).
    fn restore_playback(&mut self, was_playing: bool) -> Vec<Effect> {
        if self.ended || self.wants_playing == was_playing {
            return Vec::new();
        }
        self.wants_playing = was_playing;
        vec![if was_playing { Effect::Resume } else { Effect::Pause }]
    }
}

/// Copie bornée d'une saisie refusée, pour le message : ni caractère de contrôle ni caractère invisible ou de sens
/// d'écriture (la saisie vient d'un champ de texte, donc de l'utilisateur ou d'un collage).
fn echo_of(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let clean: String = text.trim().chars().filter(|c| !hidden(*c)).collect();
    if clean.chars().count() > GOTO_ECHO_CHARS {
        let mut cut: String = clean.chars().take(GOTO_ECHO_CHARS).collect();
        cut.push('…');
        cut
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{KeyCode, Modifiers};
    use crate::errors::ErrorKind;

    const DURATION: i64 = 60_000_000;

    fn model() -> Model {
        Model::new(ActionTable::standard().unwrap())
    }

    fn playing_model() -> Model {
        let mut m = model();
        m.opening();
        m.started(DURATION);
        m
    }

    #[test]
    fn given_a_video_when_another_file_is_being_opened_or_fails_then_no_video_is_current_so_no_position_is_saved() {
        let mut m = playing_model();
        assert!(m.has_video());
        m.opening();
        assert!(!m.has_video(), "ouverture : plus de vidéo courante");
        assert_eq!((m.position_us(), m.duration_us()), (0, 0));
        m.failed(UserError::new(ErrorKind::Corrupt));
        assert!(!m.has_video(), "erreur : plus de vidéo courante");
    }

    fn t(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn key(code: KeyCode) -> Input {
        Input::key(code)
    }

    fn seeks(effects: &[Effect]) -> Vec<i64> {
        effects
            .iter()
            .filter_map(|e| if let Effect::Seek { target_us, .. } = e { Some(*target_us) } else { None })
            .collect()
    }

    // --- C2, C21 : lecture, pause, clavier ---

    #[test]
    fn given_a_playing_video_when_space_is_pressed_then_it_pauses_and_the_next_press_resumes() {
        let mut m = playing_model();
        assert!(m.is_playing());
        assert_eq!(m.handle(key(KeyCode::Space), t(0)), [Effect::Pause]);
        assert!(!m.is_playing());
        assert_eq!(m.handle(key(KeyCode::Space), t(1)), [Effect::Resume]);
        assert!(m.is_playing());
    }

    #[test]
    fn given_the_keyboard_the_mouse_and_a_button_when_play_pause_is_asked_then_all_take_the_same_path() {
        let by_key = playing_model().handle(key(KeyCode::Space), t(0));
        let by_click = playing_model().handle(Input::gesture(Gesture::Click), t(0));
        let by_button = playing_model().perform(ActionId::PlayPause);
        assert_eq!(by_key, by_click);
        assert_eq!(by_key, by_button);
    }

    #[test]
    fn given_the_arrows_when_pressed_then_the_position_moves_by_5_seconds_within_bounds() {
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        assert_eq!(seeks(&m.handle(key(KeyCode::Right), t(0))), [35_000_000]);
        assert_eq!(seeks(&m.handle(key(KeyCode::Left), t(1))), [30_000_000]);
        assert_eq!(seeks(&m.handle(key(KeyCode::Home), t(2))), [0]);
        assert_eq!(seeks(&m.handle(key(KeyCode::Left), t(3))), [0], "borné au début");
        assert_eq!(seeks(&m.handle(key(KeyCode::End), t(4))), [DURATION - END_GUARD_US]);
        assert_eq!(seeks(&m.handle(key(KeyCode::Right), t(5))), [DURATION - END_GUARD_US], "borné à la fin");
    }

    #[test]
    fn given_an_unbound_key_when_pressed_then_nothing_happens() {
        let mut m = playing_model();
        for input in [key(KeyCode::Char('f')), Input::Key(KeyCode::Char('q'), Modifiers::CTRL), key(KeyCode::PageUp)] {
            assert!(m.handle(input, t(0)).is_empty());
        }
        assert!(m.is_playing());
    }

    // --- C40 : souris ---

    #[test]
    fn given_a_click_on_the_video_when_it_comes_then_playback_pauses_and_the_next_click_resumes() {
        let mut m = playing_model();
        assert_eq!(m.handle(Input::gesture(Gesture::Click), t(0)), [Effect::Pause]);
        assert_eq!(m.handle(Input::gesture(Gesture::Click), t(2_000)), [Effect::Resume]);
    }

    #[test]
    fn given_a_double_click_when_playing_then_fullscreen_toggles_and_playback_is_as_before() {
        let mut m = playing_model();
        let mut effects = m.handle(Input::gesture(Gesture::Click), t(0));
        effects.extend(m.handle(Input::gesture(Gesture::Click), t(120)));
        effects.extend(m.handle(Input::gesture(Gesture::DoubleClick), t(125)));
        assert!(effects.contains(&Effect::SetFullscreen(true)));
        assert!(m.is_fullscreen());
        assert!(m.is_playing(), "l'état d'avant le double clic est la lecture");
    }

    #[test]
    fn given_a_double_click_when_paused_then_fullscreen_toggles_and_it_stays_paused() {
        let mut m = playing_model();
        m.handle(Input::gesture(Gesture::Click), t(0)); // pause
        assert!(!m.is_playing());
        m.handle(Input::gesture(Gesture::Click), t(2_000));
        m.handle(Input::gesture(Gesture::Click), t(2_100));
        let effects = m.handle(Input::gesture(Gesture::DoubleClick), t(2_105));
        assert!(effects.contains(&Effect::SetFullscreen(true)));
        assert!(!m.is_playing(), "pause avant, pause après");
    }

    #[test]
    fn given_a_double_click_reported_after_only_one_click_when_it_comes_then_playback_is_still_restored() {
        let mut m = playing_model();
        m.handle(Input::gesture(Gesture::Click), t(0)); // pause
        let effects = m.handle(Input::gesture(Gesture::DoubleClick), t(100));
        assert_eq!(effects, [Effect::SetFullscreen(true), Effect::Resume]);
        assert!(m.is_playing());
    }

    #[test]
    fn given_a_wheel_notch_with_a_modifier_when_no_binding_exists_then_nothing_happens() {
        // Le geste porte ses modificateurs : Ctrl+molette ne se confond pas avec la molette seule (socle du lot 2).
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        for modifiers in [Modifiers::CTRL, Modifiers::ALT] {
            assert!(m.handle(Input::Gesture(Gesture::WheelForward, modifiers), t(0)).is_empty());
        }
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        assert_eq!(seeks(&m.handle(Input::Gesture(Gesture::WheelForward, shift), t(1))), [35_000_000]);
    }

    #[test]
    fn given_the_wheel_when_turned_then_the_position_moves_by_5_seconds_and_stays_within_bounds() {
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        assert_eq!(seeks(&m.handle(Input::Gesture(Gesture::WheelForward, shift), t(0))), [35_000_000]);
        assert_eq!(seeks(&m.handle(Input::Gesture(Gesture::WheelBackward, shift), t(1))), [30_000_000]);
        m.position(2_000_000, m.seek_serial());
        assert_eq!(seeks(&m.handle(Input::Gesture(Gesture::WheelBackward, shift), t(2))), [0]);
        m.position(DURATION, m.seek_serial());
        assert_eq!(seeks(&m.handle(Input::Gesture(Gesture::WheelForward, shift), t(3))), [DURATION - END_GUARD_US]);
    }

    #[test]
    fn given_20_notches_in_a_burst_when_turned_then_targets_accumulate_before_the_engine_answers() {
        let mut m = playing_model();
        m.position(0, m.seek_serial());
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        let mut last = Vec::new();
        for notch in 0..20 {
            last = seeks(&m.handle(Input::Gesture(Gesture::WheelForward, shift), t(notch * 5)));
        }
        assert_eq!(last, [(20 * STEP_US).min(DURATION - END_GUARD_US)]);
    }

    #[test]
    fn given_a_stale_position_when_a_seek_is_pending_then_it_is_ignored() {
        let mut m = playing_model();
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        let effects = m.handle(Input::Gesture(Gesture::WheelForward, shift), t(0));
        let Effect::Seek { serial, .. } = effects[0] else { panic!("seek attendu") };
        m.position(1_000_000, serial.wrapping_sub(1));
        assert_eq!(m.position_us(), STEP_US, "position d'avant le seek ignorée");
        m.position(5_100_000, serial);
        assert_eq!(m.position_us(), 5_100_000);
    }

    #[test]
    fn given_no_file_an_error_or_the_preferences_panel_when_clicked_or_scrolled_then_nothing_happens() {
        let gestures = [
            Gesture::Click,
            Gesture::DoubleClick,
            Gesture::WheelForward,
            Gesture::WheelBackward,
            Gesture::WheelRight,
            Gesture::WheelLeft,
        ];
        let mut empty = model();
        let mut opening = model();
        opening.opening();
        let mut error = playing_model();
        error.failed(UserError::new(ErrorKind::Corrupt));
        let mut prefs = playing_model();
        prefs.perform(ActionId::Preferences);
        for (label, m) in [
            ("aucun fichier", &mut empty),
            ("ouverture", &mut opening),
            ("erreur", &mut error),
            ("préférences", &mut prefs),
        ] {
            for gesture in gestures {
                assert!(m.handle(Input::gesture(gesture), t(0)).is_empty(), "{label} {gesture:?}");
            }
        }
        assert_eq!(error.screen().clone(), Screen::Error(UserError::new(ErrorKind::Corrupt)));
        assert!(!prefs.is_playing() && !prefs.is_fullscreen(), "les gestes sous le panneau n'ont rien changé");
    }

    #[test]
    fn given_a_button_when_pressed_then_only_the_action_of_that_control_runs() {
        // Un bouton appelle `perform` : aucun geste de la zone vidéo (pas de pause en plus d'une ouverture).
        let mut m = playing_model();
        assert_eq!(m.perform(ActionId::Open), [Effect::OpenDialog]);
        assert!(m.is_playing());
    }

    #[test]
    fn given_the_lifecycle_when_followed_then_the_status_tells_each_step_and_codes_are_the_list_order() {
        let mut m = model();
        assert_eq!(m.status(), Status::Empty);
        m.opening();
        assert_eq!(m.status(), Status::Opening);
        m.started(60_000_000);
        assert_eq!(m.status(), Status::Playing);
        m.handle(key(KeyCode::Space), t(0));
        assert_eq!(m.status(), Status::Paused);
        m.handle(key(KeyCode::Space), t(1));
        m.ended();
        assert_eq!(m.status(), Status::Ended);
        m.failed(UserError::new(crate::ErrorKind::Corrupt));
        assert_eq!(m.status(), Status::Failed);
        let codes: Vec<i32> = Status::ALL.iter().map(|status| status.code()).collect();
        assert_eq!(codes, [0, 1, 2, 3, 4, 5]);
    }

    // --- C37, plein écran ---

    #[test]
    fn given_a_video_when_f11_or_alt_enter_is_pressed_then_fullscreen_toggles_and_escape_leaves_it() {
        let mut m = playing_model();
        assert_eq!(m.handle(key(KeyCode::F(11)), t(0)), [Effect::SetFullscreen(true)]);
        assert_eq!(m.handle(Input::Key(KeyCode::Enter, Modifiers::ALT), t(1)), [Effect::SetFullscreen(false)]);
        m.handle(key(KeyCode::F(11)), t(2));
        assert_eq!(m.handle(key(KeyCode::Escape), t(3)), [Effect::SetFullscreen(false)]);
        assert!(!m.is_fullscreen());
        assert!(m.handle(key(KeyCode::Escape), t(4)).is_empty(), "Échap hors plein écran ne fait rien");
    }

    #[test]
    fn given_fullscreen_when_tab_is_pressed_then_it_enters_the_bar_once_and_then_the_toolkit_walks_its_controls() {
        let mut m = playing_model();
        m.handle(key(KeyCode::F(11)), t(0));
        assert_eq!(m.handle(key(KeyCode::Tab), t(1)), [Effect::FocusBar]);
        m.set_bar_focused(true);
        assert!(m.handle(key(KeyCode::Tab), t(2)).is_empty(), "dans la barre, Tab revient au système de focus");
        assert!(!m.is_bound(key(KeyCode::Tab)), "la fenêtre laisse remonter Tab");
        assert_eq!(m.handle(key(KeyCode::Escape), t(3)), [Effect::SetFullscreen(false)]);
        assert!(m.handle(key(KeyCode::Tab), t(4)).is_empty(), "hors plein écran, Tab n'est jamais lié");
        m.handle(key(KeyCode::F(11)), t(5));
        assert_eq!(
            m.handle(key(KeyCode::Tab), t(6)),
            [Effect::FocusBar],
            "sortir du plein écran oublie le focus de la barre"
        );
    }

    #[test]
    fn given_no_video_when_fullscreen_is_asked_then_nothing_happens() {
        let mut m = model();
        assert!(m.handle(key(KeyCode::F(11)), t(0)).is_empty());
        assert!(!m.is_fullscreen());
    }

    #[test]
    fn given_fullscreen_when_tab_is_pressed_then_the_bar_takes_the_focus_and_otherwise_nothing_is_asked() {
        let mut m = playing_model();
        assert!(m.handle(key(KeyCode::Tab), t(0)).is_empty());
        m.handle(key(KeyCode::F(11)), t(1));
        assert_eq!(m.handle(key(KeyCode::Tab), t(2)), [Effect::FocusBar]);
    }

    // --- C8 à C11 : erreurs ---

    #[test]
    fn given_an_error_when_escape_is_pressed_then_it_closes_and_the_player_accepts_a_new_file() {
        let mut m = playing_model();
        m.failed(UserError::new(ErrorKind::DecoderStopped));
        assert!(!m.is_playing());
        assert_eq!(m.error().map(|e| e.kind), Some(ErrorKind::DecoderStopped));
        assert!(m.handle(key(KeyCode::Escape), t(0)).is_empty());
        assert_eq!(*m.screen(), Screen::Empty);
        assert_eq!(m.perform(ActionId::Open), [Effect::OpenDialog]);
        m.opening();
        m.started(DURATION);
        assert!(m.is_playing());
    }

    #[test]
    fn given_an_error_in_fullscreen_when_it_arrives_then_fullscreen_is_left_so_the_error_can_be_read() {
        let mut m = playing_model();
        m.handle(key(KeyCode::F(11)), t(0));
        let effects = m.failed(UserError::new(ErrorKind::Corrupt));
        assert_eq!(effects, [Effect::SetFullscreen(false)]);
        assert!(!m.is_fullscreen());
    }

    #[test]
    fn given_an_error_when_play_or_seek_keys_are_pressed_then_nothing_happens() {
        let mut m = playing_model();
        m.failed(UserError::new(ErrorKind::Unsupported));
        for input in
            [key(KeyCode::Space), key(KeyCode::Left), key(KeyCode::Right), key(KeyCode::Home), key(KeyCode::End)]
        {
            assert!(m.handle(input, t(0)).is_empty());
        }
    }

    // --- C41 : l'état « lecture » qui pilote l'anti-veille ---

    #[test]
    fn given_the_life_of_a_file_when_it_goes_through_each_state_then_is_playing_is_true_only_while_playing() {
        let mut m = model();
        let mut states = vec![m.is_playing()];
        m.opening();
        states.push(m.is_playing()); // ouverture : pas encore de lecture
        m.started(DURATION);
        states.push(m.is_playing()); // lecture
        m.handle(key(KeyCode::Space), t(0));
        states.push(m.is_playing()); // pause
        m.handle(key(KeyCode::Space), t(1));
        states.push(m.is_playing()); // reprise
        m.ended();
        states.push(m.is_playing()); // Eos
        m.handle(key(KeyCode::Space), t(2));
        states.push(m.is_playing()); // relecture
        m.failed(UserError::new(ErrorKind::DecoderStopped));
        states.push(m.is_playing()); // fils tué
        m.closed();
        states.push(m.is_playing()); // fermeture
        assert_eq!(states, [false, false, true, false, true, false, true, false, false]);
    }

    #[test]
    fn given_a_finished_video_when_play_is_asked_then_it_restarts_from_the_beginning() {
        let mut m = playing_model();
        m.ended();
        assert!(m.is_ended() && !m.is_playing());
        let effects = m.handle(key(KeyCode::Space), t(0));
        assert_eq!(seeks(&effects), [0]);
        assert!(effects.contains(&Effect::Resume));
        assert!(m.is_playing());
    }

    #[test]
    fn given_a_new_file_when_it_opens_in_fullscreen_then_the_old_session_state_is_forgotten() {
        let mut m = playing_model();
        m.handle(key(KeyCode::F(11)), t(0));
        m.position(20_000_000, m.seek_serial());
        let effects = m.opening();
        assert_eq!(effects, [Effect::SetFullscreen(false)]);
        assert_eq!((m.position_us(), m.duration_us()), (0, 0));
        assert_eq!(*m.screen(), Screen::Opening);
    }

    /// 4.6 : sans fichier ou sur une erreur affichée, l'action ne fait rien ; sur une vidéo, elle va au moteur.
    #[test]
    fn given_the_next_audio_track_action_when_performed_then_only_a_playing_video_forwards_it() {
        assert!(model().perform(ActionId::NextAudioTrack).is_empty());
        assert_eq!(playing_model().perform(ActionId::NextAudioTrack), [Effect::NextAudioTrack]);
    }

    #[test]
    fn given_every_action_when_performed_on_an_empty_player_then_nothing_but_open_and_preferences_does_anything() {
        let mut m = model();
        for action in ActionId::ALL {
            let effects = m.perform(action);
            match action {
                ActionId::Open => assert_eq!(effects, [Effect::OpenDialog]),
                ActionId::OpenFolder => assert_eq!(effects, [Effect::OpenFolderDialog]),
                ActionId::Preferences => assert_eq!(effects, [Effect::OpenPreferences]),
                ActionId::ToggleAlwaysOnTop => assert_eq!(effects, [Effect::ToggleAlwaysOnTop]),
                ActionId::OpenContextMenu => assert_eq!(effects, [Effect::OpenContextMenu]),
                ActionId::Shortcuts => assert_eq!(effects, [Effect::SetShortcutsOpen(true)]),
                ActionId::CloseShortcuts => assert_eq!(effects, [Effect::SetShortcutsOpen(false)]),
                ActionId::Properties => assert_eq!(effects, [Effect::OpenProperties]),
                ActionId::Equalizer => assert_eq!(effects, [Effect::SetEqualizerOpen(true)]),
                ActionId::CloseEqualizer => assert_eq!(effects, [Effect::SetEqualizerOpen(false)]),
                other => assert!(effects.is_empty(), "{other:?} : {effects:?}"),
            }
        }
    }

    // --- Sous-lot 2.4 : fichier suivant et précédent, emplacement, fermer ---

    #[test]
    fn given_a_video_when_a_file_action_is_performed_then_the_matching_effect_is_asked() {
        let mut m = playing_model();
        assert_eq!(m.perform(ActionId::NextFile), [Effect::NextFile]);
        assert_eq!(m.perform(ActionId::PreviousFile), [Effect::PreviousFile]);
        assert_eq!(m.perform(ActionId::OpenLocation), [Effect::OpenLocation]);
        assert_eq!(m.perform(ActionId::CloseFile), [Effect::CloseFile]);
        // Aussi à la fin du flux : l'image reste affichée, c'est là qu'on demande le suivant.
        m.ended();
        assert_eq!(m.perform(ActionId::NextFile), [Effect::NextFile]);
    }

    #[test]
    fn given_no_video_or_the_panel_open_when_a_file_action_is_performed_then_nothing_happens() {
        let mut empty = model();
        let mut opening = model();
        opening.opening();
        let mut failed = model();
        failed.failed(UserError::new(ErrorKind::Corrupt));
        let mut panel = playing_model();
        panel.perform(ActionId::Preferences);
        for m in [&mut empty, &mut opening, &mut failed, &mut panel] {
            for action in [ActionId::NextFile, ActionId::PreviousFile, ActionId::OpenLocation, ActionId::CloseFile] {
                assert!(m.perform(action).is_empty(), "{action:?}");
            }
        }
    }

    #[test]
    fn given_a_playing_video_when_an_error_is_reported_then_it_is_shown_over_the_paused_video_and_the_file_stays() {
        let mut m = playing_model();
        m.position(20_000_000, m.seek_serial());
        let effects = m.report(UserError::new(ErrorKind::FolderUnreadable));
        assert_eq!(effects, [Effect::Pause]);
        assert_eq!(m.error().map(|e| e.kind), Some(ErrorKind::FolderUnreadable));
        assert!(m.notice_shown() && m.has_video() && !m.is_playing());
        assert_eq!((m.position_us(), m.duration_us()), (20_000_000, DURATION), "le fichier courant reste");
        assert_eq!(m.status(), Status::Paused);
    }

    #[test]
    fn given_a_reported_error_when_escape_is_pressed_then_the_video_comes_back_paused_and_usable() {
        let mut m = playing_model();
        m.report(UserError::new(ErrorKind::Missing));
        assert!(m.handle(key(KeyCode::Escape), t(0)).is_empty());
        assert!(m.error().is_none() && !m.notice_shown());
        assert_eq!(m.screen(), &Screen::Video);
        assert!(!m.is_playing(), "la lecture ne reprend pas toute seule");
        assert_eq!(m.perform(ActionId::PlayPause), [Effect::Resume]);
        assert_eq!(m.perform(ActionId::NextFile), [Effect::NextFile]);
    }

    #[test]
    fn given_a_reported_error_when_the_user_acts_on_the_video_then_nothing_happens_until_it_is_dismissed() {
        let mut m = playing_model();
        m.report(UserError::new(ErrorKind::Missing));
        assert!(m.handle(Input::gesture(Gesture::Click), t(0)).is_empty());
        assert!(m.perform(ActionId::PlayPause).is_empty());
        assert!(m.perform(ActionId::Forward).is_empty());
        assert!(m.perform(ActionId::ToggleFullscreen).is_empty());
        assert!(!m.is_fullscreen());
    }

    #[test]
    fn given_a_reported_error_in_fullscreen_when_reported_then_the_fullscreen_is_left_so_the_error_shows() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleFullscreen);
        let effects = m.report(UserError::new(ErrorKind::LocationFailed));
        assert_eq!(effects, [Effect::SetFullscreen(false), Effect::Pause]);
        assert!(!m.is_fullscreen());
    }

    #[test]
    fn given_a_paused_video_or_no_video_when_an_error_is_reported_then_no_pause_is_sent() {
        let mut paused = playing_model();
        paused.perform(ActionId::PlayPause);
        assert!(paused.report(UserError::new(ErrorKind::Missing)).is_empty());
        assert!(paused.notice_shown());
        // Sans vidéo, c'est l'erreur ordinaire du lot 1 : elle remplace la zone, Échap ramène à l'accueil.
        let mut empty = model();
        assert!(empty.report(UserError::new(ErrorKind::Missing)).is_empty());
        assert_eq!(empty.screen(), &Screen::Error(UserError::new(ErrorKind::Missing)));
        assert!(!empty.notice_shown());
        empty.perform(ActionId::DismissError);
        assert_eq!(empty.screen(), &Screen::Empty);
    }

    #[test]
    fn given_the_goto_box_open_when_an_error_is_reported_then_the_box_closes_and_cannot_reopen_until_dismissed() {
        let mut m = playing_model();
        m.perform(ActionId::GotoTime);
        assert!(m.goto_open());
        m.report(UserError::new(ErrorKind::Missing));
        assert!(!m.goto_open());
        m.perform(ActionId::GotoTime);
        assert!(!m.goto_open(), "pas de boîte sous l'erreur");
        m.perform(ActionId::DismissError);
        m.perform(ActionId::GotoTime);
        assert!(m.goto_open());
    }

    #[test]
    fn given_a_reported_error_when_another_file_opens_then_the_error_is_forgotten() {
        let mut m = playing_model();
        m.report(UserError::new(ErrorKind::Missing));
        m.opening();
        assert!(!m.notice_shown() && m.error().is_none());
        m.started(DURATION);
        assert!(m.error().is_none());
    }

    // --- 2.6 : toujours au-dessus et vue minimale (C88, C90) ---

    const CTRL_SHIFT: Modifiers = Modifiers { ctrl: true, alt: false, shift: true };

    fn ctrl_shift_v() -> Input {
        Input::Key(KeyCode::Char('v'), CTRL_SHIFT)
    }

    #[test]
    fn given_ctrl_shift_a_a_button_or_the_panel_when_always_on_top_is_asked_then_one_effect_takes_the_same_path() {
        let by_key = model().handle(Input::Key(KeyCode::Char('a'), CTRL_SHIFT), t(0));
        assert_eq!(by_key, [Effect::ToggleAlwaysOnTop]);
        assert_eq!(playing_model().perform(ActionId::ToggleAlwaysOnTop), [Effect::ToggleAlwaysOnTop]);
        let mut fullscreen = playing_model();
        fullscreen.perform(ActionId::ToggleFullscreen);
        assert_eq!(
            fullscreen.perform(ActionId::ToggleAlwaysOnTop),
            [Effect::ToggleAlwaysOnTop],
            "aussi en plein écran"
        );
    }

    #[test]
    fn given_a_video_when_the_minimal_view_is_toggled_then_it_enters_and_the_same_key_or_escape_leaves_it() {
        let mut m = playing_model();
        assert!(!m.is_minimal(), "la vue normale est celle du démarrage");
        assert!(m.handle(ctrl_shift_v(), t(0)).is_empty());
        assert!(m.is_minimal());
        assert!(m.is_playing(), "la lecture continue");
        m.handle(key(KeyCode::Escape), t(1));
        assert!(!m.is_minimal(), "Échap quitte la vue minimale");
        m.handle(ctrl_shift_v(), t(2));
        m.handle(ctrl_shift_v(), t(3));
        assert!(!m.is_minimal(), "la même touche la quitte");
    }

    #[test]
    fn given_the_normal_view_when_escape_is_pressed_then_it_changes_nothing() {
        let mut m = playing_model();
        assert!(m.handle(key(KeyCode::Escape), t(0)).is_empty());
        assert!(m.is_playing() && !m.is_minimal());
    }

    #[test]
    fn given_no_video_when_the_minimal_view_is_asked_then_nothing_happens() {
        let mut opening = model();
        opening.opening();
        for mut m in [model(), opening] {
            assert!(m.perform(ActionId::ToggleMinimal).is_empty());
            assert!(!m.is_minimal());
        }
    }

    #[test]
    fn given_the_minimal_view_when_a_file_is_closed_then_the_player_goes_back_to_the_normal_view() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleMinimal);
        m.closed();
        assert!(!m.is_minimal());
    }

    #[test]
    fn given_the_minimal_view_when_an_error_arrives_then_it_stays_shown_until_dismissed_then_escape_leaves_the_view() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleMinimal);
        m.failed(UserError::new(ErrorKind::Corrupt));
        assert!(m.is_minimal(), "la vue minimale ne cache pas l'erreur : elle reste, avec ses boutons");
        assert_eq!(m.error(), Some(&UserError::new(ErrorKind::Corrupt)));
        // Le bouton « Quitter la vue minimale » : l'erreur reste affichée.
        let mut with_button = m.clone();
        with_button.perform(ActionId::ExitMinimal);
        assert!(!with_button.is_minimal() && with_button.error().is_some());
        // Au clavier : Échap ferme d'abord l'erreur, puis la vue.
        m.handle(key(KeyCode::Escape), t(0));
        assert!(m.error().is_none() && m.is_minimal());
        m.handle(key(KeyCode::Escape), t(1));
        assert!(!m.is_minimal());
    }

    #[test]
    fn given_the_minimal_view_in_fullscreen_when_escape_is_pressed_then_the_fullscreen_is_left_first() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleMinimal);
        m.perform(ActionId::ToggleFullscreen);
        assert_eq!(m.handle(key(KeyCode::Escape), t(0)), [Effect::SetFullscreen(false)]);
        assert!(m.is_minimal(), "le plein écran quitté, la vue minimale reste");
        m.handle(key(KeyCode::Escape), t(1));
        assert!(!m.is_minimal());
    }

    #[test]
    fn given_the_preferences_panel_when_the_minimal_view_is_toggled_then_nothing_changes() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert!(m.handle(ctrl_shift_v(), t(0)).is_empty());
        assert!(!m.is_minimal());
        assert!(m.preferences_open());
    }

    #[test]
    fn given_the_minimal_view_when_playback_keys_and_gestures_are_used_then_they_still_work() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleMinimal);
        assert_eq!(m.handle(key(KeyCode::Space), t(0)), [Effect::Pause]);
        assert_eq!(m.handle(Input::gesture(Gesture::DoubleClick), t(1_000)), [Effect::SetFullscreen(true)]);
    }

    // --- 2.16 : indicateur de débit (C74) ---

    #[test]
    fn given_a_video_when_the_bitrate_indicator_is_toggled_then_it_switches_on_and_off() {
        let mut m = playing_model();
        assert!(!m.is_bitrate_shown(), "caché au démarrage");
        assert_eq!(m.perform(ActionId::ToggleBitrate), [Effect::ToggleBitrate(true)]);
        assert!(m.is_bitrate_shown());
        assert_eq!(m.perform(ActionId::ToggleBitrate), [Effect::ToggleBitrate(false)]);
        assert!(!m.is_bitrate_shown());
    }

    #[test]
    fn given_no_video_when_the_bitrate_indicator_is_toggled_then_nothing_happens() {
        let mut opening = model();
        opening.opening();
        for mut m in [model(), opening] {
            assert!(m.perform(ActionId::ToggleBitrate).is_empty());
            assert!(!m.is_bitrate_shown());
        }
    }

    #[test]
    fn given_the_preferences_panel_when_the_bitrate_indicator_is_toggled_then_nothing_changes() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert!(m.perform(ActionId::ToggleBitrate).is_empty());
        assert!(!m.is_bitrate_shown());
    }

    #[test]
    fn given_the_bitrate_indicator_shown_when_the_file_is_closed_then_it_is_reset() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleBitrate);
        assert!(m.is_bitrate_shown());
        m.closed();
        assert!(!m.is_bitrate_shown());
    }

    #[test]
    fn given_the_bitrate_shown_when_toggled_again_then_it_is_hidden_and_a_late_reply_shows_nothing() {
        let mut m = playing_model();
        let on = m.handle(Input::Key(KeyCode::Char('d'), Modifiers { ctrl: true, alt: false, shift: true }), t(0));
        assert_eq!(on, [Effect::ToggleBitrate(true)]);
        assert_eq!(m.bitrate_message(Some(4_000_000)), Some(OsdMessage::debit(Some(4_000_000))));
        let off = m.handle(Input::Key(KeyCode::Char('d'), Modifiers { ctrl: true, alt: false, shift: true }), t(1));
        assert_eq!(off, [Effect::ToggleBitrate(false)], "le second appui masque et arrête le sondage");
        assert_eq!(m.bitrate_message(Some(4_000_000)), None, "une réponse tardive ne réaffiche rien");
    }

    // --- 1.9 : panneau des préférences (maquette, choix 5) ---

    #[test]
    fn given_a_playing_video_when_the_panel_opens_then_playback_pauses_and_stays_paused_after_it_closes() {
        let mut m = playing_model();
        let effects = m.handle(Input::Key(KeyCode::Char(','), Modifiers::CTRL), t(0));
        assert_eq!(effects, [Effect::Pause, Effect::OpenPreferences]);
        assert!(m.preferences_open() && !m.is_playing());
        assert_eq!(m.perform(ActionId::ClosePreferences), []);
        assert!(!m.preferences_open());
        assert!(!m.is_playing(), "la lecture ne reprend pas toute seule");
        assert_eq!(m.perform(ActionId::PlayPause), [Effect::Resume]);
    }

    #[test]
    fn given_a_paused_video_or_no_file_when_the_panel_opens_then_no_pause_is_sent() {
        let mut paused = playing_model();
        paused.perform(ActionId::PlayPause);
        assert_eq!(paused.perform(ActionId::Preferences), [Effect::OpenPreferences]);
        assert_eq!(model().perform(ActionId::Preferences), [Effect::OpenPreferences]);
    }

    #[test]
    fn given_the_fullscreen_when_the_panel_opens_then_the_fullscreen_is_left_first() {
        let mut m = playing_model();
        m.perform(ActionId::ToggleFullscreen);
        let effects = m.perform(ActionId::Preferences);
        assert_eq!(effects, [Effect::SetFullscreen(false), Effect::Pause, Effect::OpenPreferences]);
        assert!(!m.is_fullscreen());
    }

    #[test]
    fn given_the_panel_open_when_the_panel_is_asked_again_then_nothing_happens() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert_eq!(m.perform(ActionId::Preferences), []);
    }

    #[test]
    fn given_the_panel_closed_when_close_is_asked_then_nothing_happens() {
        let mut m = playing_model();
        assert_eq!(m.perform(ActionId::ClosePreferences), []);
        assert!(m.is_playing());
    }

    #[test]
    fn given_the_panel_open_when_escape_is_pressed_then_the_panel_closes_and_the_error_or_fullscreen_stay() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert_eq!(m.handle(key(KeyCode::Escape), t(0)), []);
        assert!(!m.preferences_open());
        let mut broken = playing_model();
        broken.failed(UserError::new(ErrorKind::Corrupt));
        broken.perform(ActionId::Preferences);
        broken.handle(key(KeyCode::Escape), t(0));
        assert!(!broken.preferences_open());
        assert!(broken.error().is_some(), "l'erreur reste affichée sous le panneau");
    }

    #[test]
    fn given_the_panel_open_when_playback_keys_or_fullscreen_are_used_then_nothing_moves() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        for input in [
            key(KeyCode::Space),
            key(KeyCode::Left),
            key(KeyCode::Right),
            key(KeyCode::Home),
            key(KeyCode::End),
            key(KeyCode::F(11)),
            Input::Key(KeyCode::Enter, Modifiers::ALT),
        ] {
            assert_eq!(m.handle(input, t(0)), [], "{input:?}");
        }
        assert!(!m.is_fullscreen() && !m.is_playing());
        assert_eq!(m.position_us(), 0);
    }

    #[test]
    fn given_the_panel_open_when_a_file_is_opened_then_the_panel_closes() {
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        m.opening();
        assert!(!m.preferences_open());
    }

    // --- 2.8 : retours à l'écran (C63) ---

    fn osds(effects: &[Effect]) -> Vec<OsdMessage> {
        effects.iter().filter_map(|e| if let Effect::Osd(message) = e { Some(message.clone()) } else { None }).collect()
    }

    #[test]
    fn given_a_video_when_faster_is_performed_then_the_speed_climbs_the_nine_steps_and_the_engine_is_told() {
        let mut m = playing_model();
        let mut seen = vec![m.rate];
        for _ in 0..4 {
            let effects = m.perform(ActionId::Faster);
            assert!(effects.contains(&Effect::Rate(m.rate)), "{effects:?}");
            seen.push(m.rate);
        }
        assert_eq!(seen, [100, 125, 150, 200, 300]);
        assert_eq!(osds(&m.perform(ActionId::Faster)), [OsdMessage::Rate { percent: 400, bounded: false }]);
    }

    #[test]
    fn given_the_top_speed_when_faster_is_performed_then_it_stays_at_400_and_the_osd_says_the_limit() {
        let mut m = playing_model();
        m.set_rate(400);
        let effects = m.perform(ActionId::Faster);
        assert_eq!(m.rate, 400, "400 ne monte pas à 401");
        assert_eq!(m.requested_rate, 400);
        assert!(effects.contains(&Effect::Rate(400)), "{effects:?}");
        assert_eq!(osds(&effects), [OsdMessage::Rate { percent: 400, bounded: true }]);
    }

    #[test]
    fn given_a_video_when_slower_is_performed_then_the_speed_descends_the_nine_steps() {
        let mut m = playing_model();
        let mut seen = vec![m.rate];
        for _ in 0..3 {
            let effects = m.perform(ActionId::Slower);
            assert!(effects.contains(&Effect::Rate(m.rate)), "{effects:?}");
            seen.push(m.rate);
        }
        assert_eq!(seen, [100, 75, 50, 25]);
    }

    #[test]
    fn given_the_lowest_speed_when_slower_is_performed_then_it_stays_at_25_and_the_osd_says_the_limit() {
        let mut m = playing_model();
        m.set_rate(25);
        let effects = m.perform(ActionId::Slower);
        assert_eq!(m.rate, 25, "25 ne descend pas à 24");
        assert_eq!(m.requested_rate, 25);
        assert!(effects.contains(&Effect::Rate(25)), "{effects:?}");
        assert_eq!(osds(&effects), [OsdMessage::Rate { percent: 25, bounded: true }]);
    }

    #[test]
    fn given_a_speed_between_two_steps_when_faster_or_slower_then_the_next_listed_step_is_taken() {
        let mut m = playing_model();
        m.set_rate(130);
        m.perform(ActionId::Faster);
        assert_eq!(m.rate, 150);
        m.set_rate(130);
        m.perform(ActionId::Slower);
        assert_eq!(m.rate, 125);
    }

    #[test]
    fn given_any_speed_when_normal_rate_is_performed_then_it_is_back_to_1x_with_its_osd() {
        for start in [25, 400, 130] {
            let mut m = playing_model();
            m.set_rate(start);
            let effects = m.perform(ActionId::NormalRate);
            assert_eq!((m.rate, m.requested_rate), (100, 100));
            assert!(effects.contains(&Effect::Rate(100)), "{effects:?}");
            assert_eq!(osds(&effects), [OsdMessage::Rate { percent: 100, bounded: false }]);
        }
    }

    #[test]
    fn given_no_video_or_a_panel_when_a_speed_action_is_performed_then_nothing_changes_and_nothing_is_sent() {
        let mut empty = model();
        for action in [ActionId::Faster, ActionId::Slower, ActionId::NormalRate] {
            assert!(empty.perform(action).is_empty(), "{action:?} sans vidéo");
        }
        assert_eq!(empty.rate, 100);
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        for action in [ActionId::Faster, ActionId::Slower, ActionId::NormalRate] {
            assert!(m.perform(action).is_empty(), "{action:?} sous les préférences");
        }
        assert_eq!(m.rate, 100);
    }

    #[test]
    fn given_the_speed_keys_when_pressed_then_the_model_changes_the_speed_through_the_table() {
        let ctrl_shift = Modifiers { ctrl: true, alt: false, shift: true };
        let mut m = playing_model();
        let effects = m.handle(Input::Key(KeyCode::Up, ctrl_shift), Duration::ZERO);
        assert_eq!(m.rate, 125);
        assert!(effects.contains(&Effect::Rate(125)), "{effects:?}");
        m.handle(Input::Key(KeyCode::Down, ctrl_shift), Duration::ZERO);
        m.handle(Input::Key(KeyCode::Down, ctrl_shift), Duration::ZERO);
        assert_eq!(m.rate, 75);
        m.handle(Input::Key(KeyCode::Enter, ctrl_shift), Duration::ZERO);
        assert_eq!(m.rate, 100);
    }

    #[test]
    fn given_a_limited_speed_when_the_engine_reports_it_then_the_displayed_speed_is_the_applied_one_whatever_the_seek()
    {
        let mut m = playing_model();
        m.set_rate(400);
        // Un seek part, puis l'avis du moteur arrive : le numéro de seek ne le rend pas périmé.
        m.seek_absolute(10_000_000);
        let effects = m.limited(200, 400);
        assert_eq!((m.rate, m.requested_rate), (200, 400));
        assert_eq!(osds(&effects), [OsdMessage::Limited { percent: 200, requested: 400 }]);
    }

    #[test]
    fn given_a_limit_notice_for_an_older_request_when_it_arrives_then_it_is_ignored() {
        let mut m = playing_model();
        m.set_rate(400);
        m.set_rate(100);
        assert!(m.limited(200, 400).is_empty(), "le moteur a déjà reçu la demande à 1x");
        assert_eq!((m.rate, m.requested_rate), (100, 100));
        let mut closed = model();
        assert!(closed.limited(200, 400).is_empty(), "sans vidéo");
        assert_eq!(closed.rate, 100);
    }

    #[test]
    fn given_a_limited_speed_when_faster_is_performed_then_the_steps_start_from_the_request() {
        let mut m = playing_model();
        m.set_rate(300);
        m.limited(150, 300);
        m.perform(ActionId::Faster);
        assert_eq!((m.rate, m.requested_rate), (400, 400), "plus vite que la demande, pas que la vitesse réelle");
    }

    #[test]
    fn speed_is_bounded_and_reset_on_open() {
        let mut m = playing_model();
        assert!(m.set_rate(450).contains(&Effect::Osd(OsdMessage::Rate { percent: 400, bounded: true })));
        assert_eq!(m.rate, 400);
        m.set_rate(-1);
        assert_eq!(m.rate, 25);
        m.opening();
        assert_eq!(m.rate, 100);
    }

    #[test]
    fn given_a_video_when_forward_is_asked_by_key_wheel_or_button_then_the_osd_says_plus_5_seconds_after_the_seek() {
        let shift = Modifiers { ctrl: false, alt: false, shift: true };
        for effects in [
            playing_model().handle(key(KeyCode::Right), t(0)),
            playing_model().handle(Input::Gesture(Gesture::WheelForward, shift), t(0)),
            playing_model().perform(ActionId::Forward),
        ] {
            let messages = osds(&effects);
            assert_eq!(messages.len(), 1, "{effects:?}");
            assert_eq!((messages[0].kind(), messages[0].amount()), ("forward", 5));
            assert!(matches!(effects[0], Effect::Seek { .. }), "le seek part d'abord : {effects:?}");
        }
    }

    #[test]
    fn given_a_video_when_back_is_asked_then_the_osd_says_minus_5_seconds() {
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        let messages = osds(&m.handle(key(KeyCode::Left), t(0)));
        assert_eq!(messages.len(), 1);
        assert_eq!((messages[0].kind(), messages[0].amount()), ("back", 5));
    }

    #[test]
    fn given_no_video_or_the_panel_open_when_forward_is_asked_then_nothing_is_shown() {
        assert!(model().perform(ActionId::Forward).is_empty(), "aucun fichier : ni saut ni retour");
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert!(osds(&m.perform(ActionId::Forward)).is_empty(), "panneau ouvert : le saut est refusé, donc muet");
    }

    #[test]
    fn given_jumps_that_do_not_say_seconds_when_done_then_start_end_and_the_position_slider_stay_silent() {
        let mut m = playing_model();
        assert!(osds(&m.perform(ActionId::Start)).is_empty());
        assert!(osds(&m.perform(ActionId::End)).is_empty());
        assert!(osds(&m.seek_absolute(10_000_000)).is_empty(), "le curseur de position n'a pas de retour");
    }

    // --- 2.9 : image par image vers l'avant (C66, C67, C68) ---

    #[test]
    fn given_a_playing_video_when_step_frame_is_triggered_then_it_pauses_and_steps_by_one_frame() {
        // C68 : en cours de lecture, l'action met en pause puis avance d'une image.
        let mut m = playing_model();
        assert!(m.is_playing());
        let effects = m.handle(Input::Key(KeyCode::Right, Modifiers::CTRL), t(0));
        assert_eq!(effects, [Effect::StepFrame]);
        assert!(!m.is_playing(), "la lecture passe en pause");
        assert_eq!(m.status(), Status::Paused);
    }

    #[test]
    fn given_a_paused_video_when_step_frame_is_repeated_then_it_stays_paused_and_emits_step_each_time() {
        // C66 : en pause, chaque appel émet un pas et garde la pause.
        let mut m = playing_model();
        m.perform(ActionId::PlayPause);
        assert!(!m.is_playing());
        for _ in 0..10 {
            assert_eq!(m.perform(ActionId::StepFrame), [Effect::StepFrame]);
            assert!(!m.is_playing());
        }
    }

    #[test]
    fn given_an_ended_video_when_step_frame_is_repeated_then_nothing_changes_and_no_error_is_shown() {
        // C67 : sur la dernière image (`ended`), rien ne change et aucune erreur n'est affichée.
        let mut m = playing_model();
        m.ended();
        assert!(m.is_ended());
        for _ in 0..3 {
            assert_eq!(m.perform(ActionId::StepFrame), []);
            assert!(m.is_ended());
            assert!(m.error().is_none());
            assert_eq!(m.position_us(), DURATION);
        }
    }

    #[test]
    fn given_no_interactive_video_when_step_frame_is_triggered_then_nothing_happens() {
        assert_eq!(model().perform(ActionId::StepFrame), []);
        let mut m = playing_model();
        m.perform(ActionId::Preferences);
        assert_eq!(m.perform(ActionId::StepFrame), []);
    }

    // --- 2.13 (sous-partie) : molette pour le volume, Maj+molette et molette horizontale pour le saut ---

    fn shift_modifiers() -> Modifiers {
        Modifiers { ctrl: false, alt: false, shift: true }
    }

    #[test]
    fn given_a_playing_video_when_wheel_turns_one_notch_then_volume_moves_by_5_percent_with_osd() {
        let mut m = playing_model();
        assert_eq!(m.volume(), 100, "volume par défaut : 100 %");
        for _ in 0..4 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        }
        assert_eq!(m.volume(), 80);
        let up = m.handle(Input::gesture(Gesture::WheelForward), t(1));
        assert_eq!(up, [Effect::Volume(85), Effect::Osd(OsdMessage::Volume { percent: 85 })]);
        let down = m.handle(Input::gesture(Gesture::WheelBackward), t(2));
        assert_eq!(down, [Effect::Volume(80), Effect::Osd(OsdMessage::Volume { percent: 80 })]);
    }

    #[test]
    fn given_playing_video_when_plain_up_or_down_pressed_then_volume_and_osd_match_ctrl() {
        let mut plain = playing_model();
        let mut ctrl = playing_model();
        let down = plain.handle(key(KeyCode::Down), t(0));
        assert_eq!(down, ctrl.handle(Input::Key(KeyCode::Down, Modifiers::CTRL), t(0)));
        assert_eq!(down, [Effect::Volume(95), Effect::Osd(OsdMessage::Volume { percent: 95 })]);
        assert_eq!(plain.volume(), 95);
        let up = plain.handle(key(KeyCode::Up), t(1));
        assert_eq!(up, ctrl.handle(Input::Key(KeyCode::Up, Modifiers::CTRL), t(1)));
        assert_eq!(up, [Effect::Volume(100), Effect::Osd(OsdMessage::Volume { percent: 100 })]);
        assert_eq!(plain.volume(), 100);
        assert_eq!(
            plain.handle_key(key(KeyCode::Down), true, t(2)),
            [Effect::Volume(95), Effect::Osd(OsdMessage::Volume { percent: 95 })],
            "une flèche tenue répète le pas, comme Ctrl+Bas"
        );
    }

    #[test]
    fn given_menu_list_or_field_focus_when_plain_up_or_down_pressed_then_volume_stays_unchanged() {
        let mut focused = playing_model();
        focused.set_control_focused(true);
        assert!(focused.handle(key(KeyCode::Up), t(0)).is_empty());
        assert!(focused.handle(key(KeyCode::Down), t(1)).is_empty());
        assert_eq!(focused.volume(), 100);
        assert_eq!(
            focused.handle(Input::Key(KeyCode::Down, Modifiers::CTRL), t(2)),
            [Effect::Volume(95), Effect::Osd(OsdMessage::Volume { percent: 95 })],
            "Ctrl+Bas reste lié pendant qu'un contrôle garde Haut/Bas"
        );

        let mut preferences = playing_model();
        preferences.perform(ActionId::Preferences);
        assert!(preferences.handle(key(KeyCode::Up), t(0)).is_empty());
        assert_eq!(preferences.volume(), 100);

        let mut goto = playing_model();
        goto.perform(ActionId::GotoTime);
        assert!(goto.goto_open());
        assert!(goto.handle(key(KeyCode::Down), t(0)).is_empty());
        assert_eq!(goto.volume(), 100);

        let mut end_choice = playing_model();
        end_choice.perform(ActionId::OpenEndChoice);
        assert!(end_choice.end_choice_open());
        assert!(end_choice.handle(key(KeyCode::Up), t(0)).is_empty());
        assert_eq!(end_choice.volume(), 100);
    }

    #[test]
    fn given_volume_at_a_bound_when_a_notch_goes_further_then_it_stays_at_the_bound_without_error() {
        let mut m = playing_model();
        for _ in 0..25 {
            assert!(m.handle(Input::gesture(Gesture::WheelForward), t(0)).contains(&Effect::Volume(100)));
        }
        assert_eq!(m.volume(), 100);
        assert_eq!(
            m.handle(Input::gesture(Gesture::WheelForward), t(1)),
            [Effect::Volume(100), Effect::Osd(OsdMessage::Volume { percent: 100 })],
            "borne haute : pas de dépassement, pas d'erreur"
        );
        for _ in 0..25 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(2));
        }
        assert_eq!(m.volume(), 0);
        assert_eq!(
            m.handle(Input::gesture(Gesture::WheelBackward), t(3)),
            [Effect::Volume(0), Effect::Osd(OsdMessage::Volume { percent: 0 })],
            "borne basse : pas de dépassement, pas d'erreur"
        );
        assert!(m.error().is_none());
    }

    #[test]
    fn given_a_playing_video_when_shift_wheel_turns_then_it_seeks_5_seconds_and_keeps_volume() {
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        let forward = m.handle(Input::Gesture(Gesture::WheelForward, shift_modifiers()), t(0));
        assert_eq!(seeks(&forward), [35_000_000]);
        assert_eq!(osds(&forward), [OsdMessage::Skip { seconds: 5 }]);
        let backward = m.handle(Input::Gesture(Gesture::WheelBackward, shift_modifiers()), t(1));
        assert_eq!(seeks(&backward), [30_000_000]);
        assert_eq!(osds(&backward), [OsdMessage::Skip { seconds: -5 }]);
        assert_eq!(m.volume(), 100, "Maj+molette ne touche pas au volume");
    }

    #[test]
    fn given_a_horizontal_wheel_event_when_it_arrives_then_it_seeks_5_seconds_like_shift_wheel() {
        let mut m = playing_model();
        m.position(30_000_000, m.seek_serial());
        let forward = m.handle(Input::gesture(Gesture::WheelRight), t(0));
        assert_eq!(seeks(&forward), [35_000_000]);
        assert_eq!(osds(&forward), [OsdMessage::Skip { seconds: 5 }]);
        let backward = m.handle(Input::gesture(Gesture::WheelLeft), t(1));
        assert_eq!(seeks(&backward), [30_000_000]);
        assert_eq!(osds(&backward), [OsdMessage::Skip { seconds: -5 }]);
        assert_eq!(m.volume(), 100);
    }

    #[test]
    fn given_a_video_model_when_wheel_turns_then_it_always_emits_volume_and_osd_without_knowing_audio_tracks() {
        // Le modèle ne connaît pas les pistes : une vidéo sans son suit le même chemin et l'OSD montre la valeur.
        // Aucun effet n'ouvre de processus son : seul le moteur, qui lance le fils audio sur piste audio, décide.
        let mut m = playing_model();
        let effects = m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        assert_eq!(effects, [Effect::Volume(95), Effect::Osd(OsdMessage::Volume { percent: 95 })]);
        assert!(effects.iter().all(|e| matches!(e, Effect::Volume(_) | Effect::Osd(_))));
    }

    #[test]
    fn given_volume_set_when_a_seek_or_a_pause_happens_then_volume_is_kept() {
        let mut m = playing_model();
        m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        m.handle(Input::gesture(Gesture::WheelBackward), t(1));
        assert_eq!(m.volume(), 90);
        m.handle(Input::Gesture(Gesture::WheelForward, shift_modifiers()), t(2));
        assert_eq!(m.volume(), 90);
        m.handle(Input::gesture(Gesture::WheelRight), t(3));
        assert_eq!(m.volume(), 90);
        m.perform(ActionId::PlayPause);
        assert_eq!(m.volume(), 90);
        m.perform(ActionId::PlayPause);
        assert_eq!(m.volume(), 90);
        assert_eq!(
            m.handle(Input::gesture(Gesture::WheelBackward), t(4)),
            [Effect::Volume(85), Effect::Osd(OsdMessage::Volume { percent: 85 })]
        );
    }

    // --- 2.13 (#70) : touche muet M ---

    #[test]
    fn given_playing_video_when_m_is_pressed_then_mute_toggles_and_restores_previous_volume_with_osd() {
        let mut m = playing_model();
        for _ in 0..4 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        }
        assert_eq!(m.volume(), 80);
        assert!(!m.is_muted());

        let muted = m.handle(key(KeyCode::Char('m')), t(1));
        assert_eq!(muted, [Effect::Volume(0), Effect::Osd(OsdMessage::Muted)]);
        assert!(m.is_muted());
        assert_eq!(m.volume(), 80);

        let restored = m.handle(key(KeyCode::Char('m')), t(2));
        assert_eq!(restored, [Effect::Volume(80), Effect::Osd(OsdMessage::Volume { percent: 80 })]);
        assert!(!m.is_muted());
        assert_eq!(m.volume(), 80);
    }

    #[test]
    fn given_saved_volume_when_restored_then_it_is_kept_unmuted_and_mute_keeps_the_pre_mute_volume() {
        let mut m = playing_model();
        m.restore_volume(40);
        assert_eq!(m.volume(), 40);
        assert!(!m.is_muted(), "le muet n'est jamais mémorisé");
        let saved = m.volume();

        m.handle(key(KeyCode::Char('m')), t(1));
        assert!(m.is_muted());
        assert_eq!(m.volume(), saved, "le volume mémorisé reste celui d'avant la coupure");

        let mut reopened = playing_model();
        reopened.restore_volume(saved);
        assert_eq!((reopened.volume(), reopened.is_muted()), (40, false));
        reopened.restore_volume(-5);
        assert_eq!(reopened.volume(), 0);
        reopened.restore_volume(250);
        assert_eq!(reopened.volume(), 100);
    }

    #[test]
    fn given_no_interactive_video_when_m_is_pressed_then_nothing_happens() {
        let mut empty = model();
        assert_eq!(empty.handle(key(KeyCode::Char('m')), t(0)), []);
        assert!(!empty.is_muted());

        let mut prefs = playing_model();
        prefs.perform(ActionId::Preferences);
        assert_eq!(prefs.handle(key(KeyCode::Char('m')), t(1)), []);
        assert!(!prefs.is_muted());
    }

    #[test]
    fn given_muted_video_when_wheel_raises_volume_then_sound_returns_at_requested_volume() {
        let mut m = playing_model();
        for _ in 0..4 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        }
        m.handle(key(KeyCode::Char('m')), t(1));
        assert!(m.is_muted());

        let unmuted = m.handle(Input::gesture(Gesture::WheelForward), t(2));
        assert_eq!(unmuted, [Effect::Volume(85), Effect::Osd(OsdMessage::Volume { percent: 85 })]);
        assert!(!m.is_muted());
        assert_eq!(m.volume(), 85);

        // Aussi a la borne haute (100 %) : monter le volume coupe le muet et retablit 100 %.
        let mut full = playing_model();
        full.handle(key(KeyCode::Char('m')), t(3));
        assert!(full.is_muted());
        let back = full.handle(Input::gesture(Gesture::WheelForward), t(4));
        assert_eq!(back, [Effect::Volume(100), Effect::Osd(OsdMessage::Volume { percent: 100 })]);
        assert!(!full.is_muted());
    }

    #[test]
    fn given_playing_video_when_m_is_held_down_then_repeats_are_ignored() {
        let mut m = playing_model();
        for _ in 0..4 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        }
        assert_eq!(m.volume(), 80);

        let muted = m.handle_key(key(KeyCode::Char('m')), false, t(1));
        assert_eq!(muted, [Effect::Volume(0), Effect::Osd(OsdMessage::Muted)]);
        assert!(m.is_muted());

        // Appui maintenu : les repetitions ne doivent pas faire alterner muet/son.
        assert_eq!(m.handle_key(key(KeyCode::Char('m')), true, t(2)), []);
        assert_eq!(m.handle_key(key(KeyCode::Char('m')), true, t(3)), []);
        assert!(m.is_muted());

        // Nouvel appui franc : retablit le volume, puis une repetition suivante est aussi ignoree.
        let restored = m.handle_key(key(KeyCode::Char('m')), false, t(4));
        assert_eq!(restored, [Effect::Volume(80), Effect::Osd(OsdMessage::Volume { percent: 80 })]);
        assert!(!m.is_muted());
        assert_eq!(m.handle_key(key(KeyCode::Char('m')), true, t(5)), []);
        assert!(!m.is_muted());

        // Les autres touches (ex. Ctrl+Bas pour le volume) continuent d'accepter la repetition.
        let vol_repeat = m.handle_key(Input::Key(KeyCode::Down, Modifiers::CTRL), true, t(6));
        assert_eq!(vol_repeat, [Effect::Volume(75), Effect::Osd(OsdMessage::Volume { percent: 75 })]);
    }

    #[test]
    fn given_muted_video_when_seek_or_pause_happens_then_it_stays_muted() {
        let mut m = playing_model();
        for _ in 0..6 {
            m.handle(Input::gesture(Gesture::WheelBackward), t(0));
        }
        assert_eq!(m.volume(), 70);
        m.handle(key(KeyCode::Char('m')), t(1));
        assert!(m.is_muted());

        let seek_wheel = m.handle(Input::Gesture(Gesture::WheelForward, shift_modifiers()), t(2));
        assert_eq!(seeks(&seek_wheel), [5_000_000], "Maj+molette doit emettre un Seek");
        assert!(seek_wheel.iter().all(|e| !matches!(e, Effect::Volume(_))));
        assert!(m.is_muted());

        let seek_key = m.handle(key(KeyCode::Right), t(3));
        assert_eq!(seeks(&seek_key), [10_000_000], "Droite doit emettre un Seek");
        assert!(seek_key.iter().all(|e| !matches!(e, Effect::Volume(_))));
        assert!(m.is_muted());

        let pause = m.perform(ActionId::PlayPause);
        assert_eq!(pause, [Effect::Pause]);
        assert!(m.is_muted());

        let resume = m.perform(ActionId::PlayPause);
        assert_eq!(resume, [Effect::Resume]);
        assert!(m.is_muted());

        let restored = m.handle(key(KeyCode::Char('m')), t(4));
        assert_eq!(restored, [Effect::Volume(70), Effect::Osd(OsdMessage::Volume { percent: 70 })]);
        assert!(!m.is_muted());
    }
}
