//! Données locales de l'application (sous-lot 1.9, branchement) : relie le stockage (`utsushi-store`) à ce que la
//! fenêtre décide et montre, **sans fenêtre** (testé avec un dossier temporaire).
//!
//! Ce module tient les règles de l'interface qui ne sont pas celles du stockage : quand une reprise est proposée,
//! quand une position est gardée ou oubliée, comment un réglage du panneau devient un réglage enregistré, quels codes
//! de message la fenêtre traduit. Aucun chemin n'y entre dans un message : seuls des codes et des noms de fichier
//! affichés à l'utilisateur lui-même (liste des récents), jamais journalisés (C29).

use std::path::{Path, PathBuf};
use utsushi_ui::menu::IntroMenu;

use utsushi_store::intro;
use utsushi_store::prefs::{
    AUDIO_DELAY_STEPS_MS, EqualizerSetting, MAX_AUDIO_CLEAR_VOICES_DB, MAX_AUDIO_NORMALIZE_TARGET, MAX_SUBTITLE_MARGIN,
    MAX_SUBTITLE_SIZE, MIN_AUDIO_CLEAR_VOICES_DB, MIN_AUDIO_NORMALIZE_TARGET, MIN_SUBTITLE_SIZE, NightStrength,
    SubtitleBackColor, SubtitleChoice, SubtitleFill, SubtitleKind, SubtitleLanguage, SubtitlePosition, SubtitleStyle,
    SubtitleTextColor,
};
use utsushi_store::{
    ColorChoice, Event, ExclusionError, Language, NotWritten, Preferences, PrefsFault, SaveOutcome, Store, StoreError,
    Theme, WindowPlacement, default_dir, resume::MAX_POSITION_SECS,
};

/// En deçà de cette position, une reprise n'est ni gardée ni proposée (le début du fichier suffit).
pub const RESUME_MIN_SECS: u32 = 5;
/// À moins de cette durée de la fin, la lecture est considérée comme terminée : la position est oubliée.
pub const RESUME_END_MARGIN_SECS: u32 = 5;

const MICROS: i64 = 1_000_000;

/// S'il resterait moins que cela après le début, on ne le passe pas.
const INTRO_MIN_REMAINING_SECS: u32 = 30;

/// Position après le début à passer (lot D-b). `None` : vidéo trop courte, on l'ouvre au début.
pub fn intro_target_us(secs: u32, duration_us: i64) -> Option<i64> {
    let target = i64::from(secs) * MICROS;
    (target + i64::from(INTRO_MIN_REMAINING_SECS) * MICROS <= duration_us).then_some(target)
}

/// Position où reprendre un fichier de `duration_us`, d'après la position gardée. `None` : repartir du début.
pub fn resume_target_us(saved_secs: u32, duration_us: i64) -> Option<i64> {
    let target = i64::from(saved_secs) * MICROS;
    let usable = saved_secs >= RESUME_MIN_SECS && target + i64::from(RESUME_END_MARGIN_SECS) * MICROS <= duration_us;
    usable.then_some(target)
}

/// Ce qu'il faut faire de la position d'un fichier qu'on quitte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// Garder cette position (secondes).
    Keep(u32),
    /// Oublier la position : fin du flux, début ou fin du fichier, durée inconnue.
    Forget,
}

/// Décide de la position à garder en quittant un fichier (fermeture, autre fichier, fin du flux).
pub fn on_leave(position_us: i64, duration_us: i64, ended: bool) -> Leave {
    let secs = u32::try_from(position_us.max(0) / MICROS).unwrap_or(u32::MAX);
    let near_end = position_us + i64::from(RESUME_END_MARGIN_SECS) * MICROS > duration_us;
    if ended || duration_us <= 0 || near_end || !(RESUME_MIN_SECS..=MAX_POSITION_SECS).contains(&secs) {
        Leave::Forget
    } else {
        Leave::Keep(secs)
    }
}

/// Lot D-b : le début passé à l'ouverture, tant que la lecture n'est pas revenue avant lui. Les 5 s minimales de la
/// reprise se comptent alors depuis ce début : sinon ouvrir puis refermer écrirait une reprise que personne n'a regardée.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IntroFloor(i64);

impl IntroFloor {
    pub fn opened_at(start_us: i64, from_intro: bool) -> Self {
        Self(if from_intro { start_us } else { 0 })
    }

    /// Une position atteinte : revenir avant le début (touche Début, saut) rétablit la règle ordinaire.
    pub fn moved(&mut self, position_us: i64) {
        if position_us < self.0 {
            self.0 = 0;
        }
    }

    fn is_unwatched(self, position_us: i64) -> bool {
        self.0 > 0 && (self.0..self.0 + i64::from(RESUME_MIN_SECS) * MICROS).contains(&position_us)
    }
}

/// Le lecteur s'ouvre en plein écran : par la préférence, ou par `--fullscreen`, qui l'emporte (C89). L'option n'a pas
/// de contraire : une case décochée ne peut pas annuler la ligne de commande.
pub fn starts_fullscreen(command_line: bool, prefs: &Preferences) -> bool {
    command_line || prefs.start_fullscreen
}

/// Un réglage modifié dans le panneau.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Language(Language),
    Theme(Theme),
    Color(ColorChoice),
    Resume(bool),
    Recents(bool),
    Private(bool),
    /// Fenêtre au-dessus des autres (sous-lot 2.6, C88).
    AlwaysOnTop(bool),
    /// Plein écran au démarrage (sous-lot 2.6, C89).
    StartFullscreen(bool),
    /// Aimantation aux bords des écrans et des fenêtres.
    MagneticEdges(bool),
    /// Repères de chapitres sur la barre de position (#76).
    ChapterMarkers(bool),
    /// Style des sous-titres texte (lot ST.12) : taille en dixièmes de pour cent, couleurs, fond, position, marge.
    SubtitleSize(u8),
    SubtitleColor(SubtitleTextColor),
    SubtitleFill(SubtitleFill),
    SubtitleBack(SubtitleBackColor),
    SubtitlePosition(SubtitlePosition),
    SubtitleMargin(u8),
    SubtitleRespect(bool),
    /// Langue préférée : `None` pour « aucune préférence ».
    SubtitleLanguage(Option<SubtitleLanguage>),
    /// La case « Retenir mon choix de sous-titres ».
    SubtitleRemember(bool),
    /// La case « Retenir la langue audio ».
    AudioRemember(bool),
    /// Voix claires (lot Son) : renfort du canal central.
    AudioClearVoices(bool),
    /// Renfort des voix claires en dB (1 à 9).
    AudioClearVoicesDb(u8),
    /// Mode nuit actif (lot Son).
    AudioNightMode(bool),
    /// Force du mode nuit.
    AudioNightStrength(NightStrength),
    AudioEqualizer(EqualizerSetting),
    /// Pas du décalage audio en ms (10, 25, 50 ou 100) ; le décalage lui-même n'est jamais retenu.
    AudioDelayStep(u16),
    /// Même volume pour tous les fichiers (#7).
    AudioNormalize(bool),
    /// Volume visé en LUFS pour la normalisation (#7), de -23 à -16.
    AudioNormalizeTarget(i8),
    /// « Réinitialiser le style » : le style revient au défaut (la langue préférée n'est pas touchée).
    SubtitleReset,
}

impl Change {
    /// Traduit ce que le panneau envoie (nom du réglage, valeur) ; `None` pour un nom ou une valeur inconnus.
    pub fn from_panel(name: &str, value: i32) -> Option<Change> {
        let flag = || match value {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        match name {
            "language" => Some(Change::Language(match value {
                0 => Language::Auto,
                1 => Language::French,
                2 => Language::English,
                _ => return None,
            })),
            "theme" => Some(Change::Theme(match value {
                0 => Theme::Dark,
                1 => Theme::Light,
                2 => Theme::HighContrast,
                _ => return None,
            })),
            "matrix" => Some(Change::Color(match value {
                0 => ColorChoice::Auto,
                1 => ColorChoice::Bt601,
                2 => ColorChoice::Bt709,
                _ => return None,
            })),
            "resume" => flag().map(Change::Resume),
            "recents" => flag().map(Change::Recents),
            "private" => flag().map(Change::Private),
            "always-on-top" => flag().map(Change::AlwaysOnTop),
            "start-fullscreen" => flag().map(Change::StartFullscreen),
            "magnetic-edges" => flag().map(Change::MagneticEdges),
            "chapter-markers" => flag().map(Change::ChapterMarkers),
            "sub-size" => u8::try_from(value)
                .ok()
                .filter(|v| (MIN_SUBTITLE_SIZE..=MAX_SUBTITLE_SIZE).contains(v))
                .map(Change::SubtitleSize),
            "sub-color" => usize::try_from(value)
                .ok()
                .and_then(|i| SubtitleTextColor::ALL.get(i).copied())
                .map(Change::SubtitleColor),
            "sub-fill" => match value {
                0 => Some(Change::SubtitleFill(SubtitleFill::None)),
                1 => Some(Change::SubtitleFill(SubtitleFill::Translucent)),
                2 => Some(Change::SubtitleFill(SubtitleFill::Opaque)),
                _ => None,
            },
            "sub-back" => usize::try_from(value)
                .ok()
                .and_then(|i| SubtitleBackColor::ALL.get(i).copied())
                .map(Change::SubtitleBack),
            "sub-position" => match value {
                0 => Some(Change::SubtitlePosition(SubtitlePosition::Top)),
                1 => Some(Change::SubtitlePosition(SubtitlePosition::Bottom)),
                _ => None,
            },
            "sub-margin" => u8::try_from(value).ok().filter(|v| *v <= MAX_SUBTITLE_MARGIN).map(Change::SubtitleMargin),
            "sub-respect" => flag().map(Change::SubtitleRespect),
            "sub-language" => match value {
                0 => Some(Change::SubtitleLanguage(None)),
                1..=6 => usize::try_from(value - 1)
                    .ok()
                    .and_then(|i| SubtitleLanguage::ALL.get(i).copied())
                    .map(|language| Change::SubtitleLanguage(Some(language))),
                _ => None,
            },
            "sub-remember" => flag().map(Change::SubtitleRemember),
            "audio-remember" => flag().map(Change::AudioRemember),
            "audio-clear-voices" => flag().map(Change::AudioClearVoices),
            "audio-clear-voices-db" => u8::try_from(value)
                .ok()
                .filter(|v| (MIN_AUDIO_CLEAR_VOICES_DB..=MAX_AUDIO_CLEAR_VOICES_DB).contains(v))
                .map(Change::AudioClearVoicesDb),
            "audio-night-mode" => flag().map(Change::AudioNightMode),
            "audio-night-strength" => match value {
                0 => Some(Change::AudioNightStrength(NightStrength::Light)),
                1 => Some(Change::AudioNightStrength(NightStrength::Medium)),
                2 => Some(Change::AudioNightStrength(NightStrength::Strong)),
                _ => None,
            },
            "audio-delay-step" => {
                u16::try_from(value).ok().filter(|v| AUDIO_DELAY_STEPS_MS.contains(v)).map(Change::AudioDelayStep)
            }
            "audio-normalize" => flag().map(Change::AudioNormalize),
            "audio-normalize-target" => i8::try_from(value)
                .ok()
                .filter(|v| (MIN_AUDIO_NORMALIZE_TARGET..=MAX_AUDIO_NORMALIZE_TARGET).contains(v))
                .map(Change::AudioNormalizeTarget),
            "sub-reset" => Some(Change::SubtitleReset),
            _ => None,
        }
    }

    fn apply_to(self, prefs: &mut Preferences) {
        match self {
            Change::Language(language) => prefs.language = language,
            Change::Theme(theme) => prefs.theme = theme,
            Change::Color(color) => prefs.color_matrix = color,
            Change::Resume(on) => prefs.resume = on,
            Change::Recents(on) => prefs.recents = on,
            Change::Private(on) => prefs.private_mode = on,
            Change::AlwaysOnTop(on) => prefs.always_on_top = on,
            Change::StartFullscreen(on) => prefs.start_fullscreen = on,
            Change::MagneticEdges(on) => prefs.magnetic_edges = on,
            Change::ChapterMarkers(on) => prefs.show_chapter_markers = on,
            Change::SubtitleSize(size) => prefs.subtitle.size = size,
            Change::SubtitleColor(color) => prefs.subtitle.color = color,
            Change::SubtitleFill(fill) => prefs.subtitle.fill = fill,
            Change::SubtitleBack(back) => prefs.subtitle.back = back,
            Change::SubtitlePosition(position) => prefs.subtitle.position = position,
            Change::SubtitleMargin(margin) => prefs.subtitle.margin = margin,
            Change::SubtitleRespect(on) => prefs.subtitle.respect_file_style = on,
            Change::SubtitleLanguage(language) => {
                prefs.subtitle_language = language;
                // Choisir une langue vaut « affichés, piste complète » ; sans langue, plus rien à afficher.
                prefs.subtitle_choice = language
                    .filter(|_| prefs.remember_subtitles)
                    .map(|_| SubtitleChoice { kind: SubtitleKind::Full, shown: true });
            }
            Change::SubtitleRemember(on) => {
                prefs.remember_subtitles = on;
                if !on {
                    prefs.subtitle_choice = None;
                }
            }
            Change::AudioRemember(on) => {
                prefs.remember_audio = on;
                if !on {
                    prefs.audio_language = None;
                }
            }
            Change::AudioClearVoices(on) => prefs.audio_clear_voices = on,
            Change::AudioClearVoicesDb(db) => prefs.audio_clear_voices_db = db,
            Change::AudioNightMode(on) => prefs.audio_night_mode = on,
            Change::AudioNightStrength(strength) => prefs.audio_night_strength = strength,
            Change::AudioEqualizer(setting) => prefs.audio_equalizer = setting.normalized(),
            Change::AudioDelayStep(step) => prefs.audio_delay_step_ms = step,
            Change::AudioNormalize(on) => prefs.audio_normalize = on,
            Change::AudioNormalizeTarget(target) => prefs.audio_normalize_target = target,
            Change::SubtitleReset => prefs.subtitle = SubtitleStyle::default(),
        }
    }
}

/// Ce que l'utilisateur a choisi en dernier pour les sous-titres du fichier qu'il quitte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitlePick {
    Track(SubtitleLanguage, SubtitleKind),
    /// « Désactivés » : la langue et le type retenus restent.
    Off,
}

impl SubtitlePick {
    fn apply_to(self, prefs: &mut Preferences) {
        let kind = match self {
            Self::Track(language, kind) => {
                prefs.subtitle_language = Some(language);
                kind
            }
            Self::Off => prefs.subtitle_choice.map_or(SubtitleKind::Full, |choice| choice.kind),
        };
        prefs.subtitle_choice = Some(SubtitleChoice { kind, shown: matches!(self, Self::Track(..)) });
    }
}

/// Pourquoi un réglage appliqué n'a pas été écrit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSaved {
    /// Mode privé : rien n'est écrit pendant la session.
    PrivateMode,
    /// Le fichier de préférences refusé attend la décision de l'utilisateur.
    FaultyFile,
}

/// Résultat d'une modification de réglage : toujours appliquée à la session, écrite ou non.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    Written,
    NotSaved(NotSaved),
    /// L'écriture a échoué (disque plein, droits...) : le réglage reste appliqué à la session.
    Failed,
}

/// Retour affiché dans le panneau (code traduit par la fenêtre, 0 : rien). Aucun texte ne porte de chemin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelNote {
    None,
    PrivateNotKept,
    FaultyFileKept,
    SaveFailed,
    Erased,
    Reset,
}

impl PanelNote {
    pub fn code(self) -> i32 {
        match self {
            PanelNote::None => 0,
            PanelNote::PrivateNotKept => 1,
            PanelNote::FaultyFileKept => 2,
            PanelNote::SaveFailed => 3,
            PanelNote::Erased => 4,
            PanelNote::Reset => 5,
        }
    }
}

impl From<Saved> for PanelNote {
    fn from(saved: Saved) -> Self {
        match saved {
            Saved::Written => PanelNote::None,
            Saved::NotSaved(NotSaved::PrivateMode) => PanelNote::PrivateNotKept,
            Saved::NotSaved(NotSaved::FaultyFile) => PanelNote::FaultyFileKept,
            Saved::Failed => PanelNote::SaveFailed,
        }
    }
}

/// Retour de la section « dossiers exclus » (code traduit par la fenêtre, 0 : rien). Aucun texte ne porte de chemin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionNote {
    None,
    /// Dossier ajouté ; la reprise ne se purge pas dossier par dossier (C95).
    Added,
    /// Dossier ajouté, des fichiers récents ont été retirés ; même remarque sur la reprise.
    AddedRecentsRemoved,
    Relative,
    NotAFolder,
    TooLong,
    Invalid,
    Full,
    /// La liste est illisible : elle n'est pas modifiée (C102).
    ListUnreadable,
    SaveFailed,
    /// Mode privé : le dossier vaut pour la session, la liste n'est pas écrite.
    PrivateNotKept,
    /// Dossier retiré de la liste.
    Removed,
}

impl ExclusionNote {
    pub fn code(self) -> i32 {
        match self {
            ExclusionNote::None => 0,
            ExclusionNote::Added => 1,
            ExclusionNote::AddedRecentsRemoved => 2,
            ExclusionNote::Relative => 3,
            ExclusionNote::NotAFolder => 4,
            ExclusionNote::TooLong => 5,
            ExclusionNote::Invalid => 6,
            ExclusionNote::Full => 7,
            ExclusionNote::ListUnreadable => 8,
            ExclusionNote::SaveFailed => 9,
            ExclusionNote::PrivateNotKept => 10,
            ExclusionNote::Removed => 11,
        }
    }

    fn of_error(error: ExclusionError) -> Self {
        match error {
            ExclusionError::Relative => ExclusionNote::Relative,
            ExclusionError::NotAFolder | ExclusionError::NoSuchEntry => ExclusionNote::NotAFolder,
            ExclusionError::TooLong => ExclusionNote::TooLong,
            ExclusionError::Invalid => ExclusionNote::Invalid,
            ExclusionError::Full => ExclusionNote::Full,
            ExclusionError::FaultyFile => ExclusionNote::ListUnreadable,
            ExclusionError::Io(_) => ExclusionNote::SaveFailed,
        }
    }
}

/// Code de message d'un fichier de préférences refusé (la fenêtre le traduit ; 1 à 10, 0 : aucun).
pub fn fault_code(fault: Option<PrefsFault>) -> i32 {
    match fault {
        None => 0,
        Some(PrefsFault::TooLarge) => 1,
        Some(PrefsFault::Unreadable) => 2,
        Some(PrefsFault::NotText) => 3,
        Some(PrefsFault::Malformed) => 4,
        Some(PrefsFault::DuplicateKey) => 5,
        Some(PrefsFault::VersionMissing) => 6,
        Some(PrefsFault::VersionInvalid) => 7,
        Some(PrefsFault::VersionOther) => 8,
        Some(PrefsFault::UnknownKey) => 9,
        Some(PrefsFault::OutOfRange) => 10,
    }
}

/// Une ligne de la liste des récents, telle que l'écran vide la montre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentItem {
    pub path: PathBuf,
    /// Nom du fichier seul (affiché à l'utilisateur, jamais journalisé).
    pub name: String,
    pub opened_at: u64,
}

/// Le stockage et les règles de l'interface qui s'y appliquent.
pub struct Data {
    /// `None` : le dossier des données est introuvable, la session est en mode privé et rien n'est écrit.
    store: Option<Store>,
    /// Réglages de la session quand il n'y a pas de stockage (le mode privé y reste vrai).
    memory: Preferences,
    /// Un autre lecteur tient les fichiers (macOS) : rien ici ne peut les effacer.
    is_held_elsewhere: bool,
    /// Choix de sous-titres qui ne doit pas être écrit (mode privé, dossier exclu, préférences refusées) : il vaut
    /// jusqu'à la fermeture du lecteur et ne rejoint jamais les réglages écrits.
    session_subtitles: Option<(Option<SubtitleLanguage>, Option<SubtitleChoice>)>,
    /// Langue audio retenue en mémoire seulement (mode privé, dossier exclu, préférences refusées).
    session_audio_language: Option<SubtitleLanguage>,
    /// Réglage d'égaliseur entendu mais pas encore écrit (les bandes changent par rafales).
    pending_equalizer: Option<EqualizerSetting>,
}

impl Data {
    pub fn new(store: Store) -> Data {
        Data {
            store: Some(store),
            memory: Preferences::default(),
            is_held_elsewhere: false,
            session_subtitles: None,
            session_audio_language: None,
            pending_equalizer: None,
        }
    }

    /// Sans dossier de données : réglages par défaut en mémoire, mode privé pour la session, rien n'est écrit.
    fn unavailable() -> Data {
        Data {
            store: None,
            memory: Preferences { private_mode: true, ..Preferences::default() },
            is_held_elsewhere: false,
            session_subtitles: None,
            session_audio_language: None,
            pending_equalizer: None,
        }
    }

    /// Ouvre le stockage dans `dir` (aucun dossier ni fichier créé tant que rien n'est à écrire). Un dossier
    /// introuvable (`Err`) ne bloque pas le démarrage : voir [`Data::storage_unavailable`].
    pub fn from_dir(dir: Result<PathBuf, StoreError>, now: u64) -> Data {
        dir.map_or_else(|_| Data::unavailable(), |dir| Data::new(Store::open(dir, now)))
    }

    /// Ouvre le stockage dans le dossier de l'utilisateur (`utsushi_store::default_dir`).
    pub fn open_default(now: u64) -> Data {
        Data::from_dir(default_dir(), now)
    }

    /// Les mêmes réglages, pour cette session seulement : un autre lecteur ouvert tient les fichiers (macOS).
    #[cfg(target_os = "macos")]
    pub fn for_this_session(self) -> Data {
        Data {
            memory: Preferences { private_mode: true, ..self.preferences() },
            store: None,
            is_held_elsewhere: true,
            session_subtitles: None,
            session_audio_language: None,
            pending_equalizer: None,
        }
    }

    /// Le dossier des données est introuvable : la session est en mode privé, l'interface le dit.
    pub fn storage_unavailable(&self) -> bool {
        self.store.is_none()
    }

    /// Les réglages en vigueur : ceux du stockage, complétés des choix de session.
    pub fn preferences(&self) -> Preferences {
        let mut prefs = self.stored_preferences();
        if let Some((language, choice)) = self.session_subtitles {
            (prefs.subtitle_language, prefs.subtitle_choice) = (language, choice);
        }
        if let Some(language) = self.session_audio_language {
            prefs.audio_language = Some(language);
        }
        if let Some(setting) = self.pending_equalizer {
            prefs.audio_equalizer = setting;
        }
        prefs
    }

    /// Le réglage vaut tout de suite pour la session ; [`Self::save_equalizer`] l'écrit.
    pub fn preview_equalizer(&mut self, setting: EqualizerSetting) {
        self.pending_equalizer = Some(setting.normalized());
    }

    /// Écrit le réglage en attente selon les règles des autres réglages ; `None` : rien n'attendait.
    pub fn save_equalizer(&mut self) -> Option<Saved> {
        let setting = self.pending_equalizer.take()?;
        Some(self.apply(Change::AudioEqualizer(setting)))
    }

    /// La seule base de ce qui s'écrit.
    fn stored_preferences(&self) -> Preferences {
        self.store.as_ref().map_or_else(|| self.memory.clone(), |store| store.preferences().clone())
    }

    /// Un choix de sous-titres fait maintenant ne doit jamais rejoindre le disque : mode privé (ou sans dossier de
    /// données), préférences refusées, liste d'exclusion illisible (C102).
    pub fn keeps_choice_off_disk(&self) -> bool {
        self.is_private() || self.fault().is_some() || self.exclusions_unreadable()
    }

    /// Retient le choix de sous-titres du fichier qu'on quitte. Case décochée : rien. `off_disk` : le fichier est dans un
    /// dossier exclu, ou rien ne devait être écrit quand le choix a été fait. Un choix identique à ce qui est déjà écrit n'écrit rien.
    pub fn remember_subtitles(&mut self, pick: SubtitlePick, off_disk: bool) {
        let mut current = self.preferences();
        if !current.remember_subtitles {
            return;
        }
        let writable = !off_disk && !self.keeps_choice_off_disk();
        if !writable {
            pick.apply_to(&mut current);
            self.session_subtitles = Some((current.subtitle_language, current.subtitle_choice));
            return;
        }
        self.session_subtitles = None;
        let stored = self.stored_preferences();
        let mut wanted = stored;
        pick.apply_to(&mut wanted);
        if let Some(store) = &mut self.store {
            // Un échec d'écriture laisse le choix appliqué à la session ; le stockage le note au journal.
            let _ = store.remember_preferences(wanted);
        }
    }

    /// Retient la langue audio choisie manuellement. Case décochée : rien. `off_disk` ou mode privé / préférences
    /// refusées / liste d'exclusion illisible : retenue en mémoire pour la session seulement, rien d'écrit sur disque.
    pub fn remember_audio_language(&mut self, language: SubtitleLanguage, off_disk: bool) {
        if !self.preferences().remember_audio {
            return;
        }
        if off_disk || self.keeps_choice_off_disk() {
            self.session_audio_language = Some(language);
            return;
        }
        self.session_audio_language = None;
        let mut wanted = self.stored_preferences();
        wanted.audio_language = Some(language);
        if let Some(store) = &mut self.store {
            let _ = store.remember_preferences(wanted);
        }
    }

    /// Le message de première utilisation (C25) doit s'afficher.
    pub fn first_use_pending(&self) -> bool {
        self.store.as_ref().is_some_and(Store::first_use_pending)
    }

    /// Le fichier de préférences a été refusé : valeurs par défaut en mémoire, rien d'enregistré (C32, C43).
    pub fn fault(&self) -> Option<PrefsFault> {
        self.store.as_ref().and_then(Store::prefs_fault)
    }

    pub fn is_private(&self) -> bool {
        self.store.as_ref().is_none_or(Store::is_private)
    }

    /// La liste des récents a un sens (option active, hors mode privé) : sinon l'écran dit qu'elle est désactivée.
    pub fn recents_enabled(&self) -> bool {
        self.preferences().recents && !self.is_private()
    }

    pub fn recents(&self) -> Vec<RecentItem> {
        let Some(store) = &self.store else { return Vec::new() };
        store
            .recents()
            .iter()
            .map(|entry| {
                let path = PathBuf::from(&entry.path);
                let name = path.file_name().map_or_else(|| entry.path.clone(), |n| n.to_string_lossy().into_owned());
                RecentItem { path, name, opened_at: entry.opened_at }
            })
            .collect()
    }

    /// Retient ou efface le dossier des captures d'image (issue #75), dans le respect du mode prive.
    pub fn set_capture_dir(&mut self, dir: Option<PathBuf>) -> Saved {
        let Some(store) = &mut self.store else {
            self.memory.capture_dir = dir;
            return Saved::NotSaved(NotSaved::PrivateMode);
        };
        match store.set_capture_dir(dir) {
            Ok(outcome) => saved(outcome),
            Err(_) => Saved::Failed,
        }
    }

    /// Applique un réglage à la session et l'écrit si les règles le permettent (C31).
    pub fn apply(&mut self, change: Change) -> Saved {
        if matches!(change, Change::SubtitleLanguage(_) | Change::SubtitleRemember(_)) {
            self.session_subtitles = None;
        }
        if matches!(change, Change::AudioRemember(_)) {
            self.session_audio_language = None;
        }
        let mut prefs = self.stored_preferences();
        change.apply_to(&mut prefs);
        let Some(store) = &mut self.store else {
            // Sans dossier, le mode privé ne se quitte pas : sinon on laisserait croire que quelque chose est gardé.
            self.memory = Preferences { private_mode: true, ..prefs };
            return Saved::NotSaved(NotSaved::PrivateMode);
        };
        match store.set_preferences(prefs) {
            Ok(outcome) => saved(outcome),
            Err(_) => Saved::Failed,
        }
    }

    /// La fenêtre se ferme : sa position et sa taille sont retenues pour la prochaine ouverture, sans case à cocher
    /// (D18). Rien n'est écrit en mode privé, sans dossier de données, ni avant l'acquittement du message de première
    /// utilisation (C87). `true` : le fichier a été écrit.
    pub fn remember_window(&mut self, placement: WindowPlacement) -> bool {
        self.store.as_mut().is_some_and(|store| store.remember_window(placement).unwrap_or(false))
    }

    /// Retient le volume (0 à 100) pour la prochaine ouverture ; sans dossier de données ou en mode privé, la
    /// valeur vaut pour la session seulement et rien n'est écrit. `true` : le fichier a été écrit.
    pub fn remember_volume(&mut self, percent: i32) -> bool {
        let volume = u8::try_from(percent.clamp(0, 100)).unwrap_or(100);
        let Some(store) = &mut self.store else {
            self.memory.volume = volume;
            return false;
        };
        store.remember_volume(volume).unwrap_or(false)
    }

    /// « Compris » : le message de première utilisation ne reviendra plus (le fichier de préférences est écrit).
    pub fn acknowledge_first_use(&mut self) -> Saved {
        self.with_store(|store| store.acknowledge_first_use().map_or(Saved::Failed, saved))
    }

    /// Décision de l'utilisateur : remplacer le fichier refusé par les réglages en cours (C32).
    pub fn replace_faulty_file(&mut self, now: u64) -> Saved {
        self.with_store(|store| store.replace_faulty_preferences(now).map_or(Saved::Failed, saved))
    }

    /// Ce que fait une opération d'écriture quand il n'y a pas de dossier de données : rien, en mode privé.
    fn with_store(&mut self, operation: impl FnOnce(&mut Store) -> Saved) -> Saved {
        self.store.as_mut().map_or(Saved::NotSaved(NotSaved::PrivateMode), operation)
    }

    /// « Réinitialiser les réglages », après confirmation (C33). `false` : le fichier n'a pas pu être supprimé.
    pub fn reset(&mut self, now: u64) -> bool {
        self.session_subtitles = None;
        self.session_audio_language = None;
        self.pending_equalizer = None;
        match &mut self.store {
            Some(store) => store.reset_preferences(now).is_ok(),
            None => {
                self.memory = Data::unavailable().memory;
                !self.is_held_elsewhere
            }
        }
    }

    /// Les dossiers exclus (forme canonique, à montrer tels quels à l'utilisateur lui-même, jamais journalisés).
    pub fn exclusions(&self) -> Vec<String> {
        self.store.as_ref().map(|store| store.exclusions().to_vec()).unwrap_or_default()
    }

    /// Ce fichier est-il dans un dossier exclu (2.7) ?
    pub fn is_excluded(&self, path: &Path) -> bool {
        self.store.as_ref().is_some_and(|store| store.is_excluded(path))
    }

    /// La liste d'exclusion est illisible : rien n'est enregistré tant qu'elle n'est pas réparée (C102).
    pub fn exclusions_unreadable(&self) -> bool {
        self.store.as_ref().is_some_and(|store| store.exclusions_fault().is_some())
    }

    /// Ajoute un dossier à la liste d'exclusion (C93, C95). Sans dossier de données, rien n'est enregistré de toute façon.
    pub fn add_exclusion(&mut self, dir: &Path) -> ExclusionNote {
        let Some(store) = &mut self.store else { return ExclusionNote::PrivateNotKept };
        match store.add_exclusion(dir) {
            Ok(added) if added.outcome != SaveOutcome::Written => ExclusionNote::PrivateNotKept,
            Ok(added) if added.recents_removed > 0 => ExclusionNote::AddedRecentsRemoved,
            Ok(_) => ExclusionNote::Added,
            Err(error) => ExclusionNote::of_error(error),
        }
    }

    /// Retire le dossier de rang `index` de la liste d'exclusion.
    pub fn remove_exclusion(&mut self, index: usize) -> ExclusionNote {
        let Some(store) = &mut self.store else { return ExclusionNote::PrivateNotKept };
        match store.remove_exclusion(index) {
            Ok(SaveOutcome::Written) => ExclusionNote::Removed,
            Ok(SaveOutcome::NotWritten(_)) => ExclusionNote::PrivateNotKept,
            Err(error) => ExclusionNote::of_error(error),
        }
    }

    /// « Réessayer » : relit la liste d'exclusion après réparation du fichier.
    pub fn reload_exclusions(&mut self) {
        if let Some(store) = &mut self.store {
            store.reload_exclusions();
        }
    }

    /// Le dossier des données (pour l'ouvrir dans l'explorateur) ; `None` s'il est introuvable.
    pub fn data_dir(&self) -> Option<PathBuf> {
        self.store.as_ref().map(|store| store.data_dir().to_path_buf())
    }

    /// « Effacer la reprise de lecture » : les positions et la clé locale (C95). `false` : un fichier n'a pas pu être supprimé.
    pub fn clear_resume(&mut self) -> bool {
        self.store.as_mut().map_or(!self.is_held_elsewhere, |store| store.clear_resume().is_ok())
    }

    pub fn clear_recents(&mut self) -> bool {
        self.store.as_mut().map_or(!self.is_held_elsewhere, |store| store.clear_recents().is_ok())
    }

    /// « Effacer l'historique », après confirmation : la liste des récents, les positions de reprise **et la clé
    /// locale** (C27, C28). Les réglages restent. `false` : un fichier n'a pas pu être supprimé.
    pub fn erase_history(&mut self) -> bool {
        self.store.as_mut().map_or(!self.is_held_elsewhere, |store| store.erase_playback_data().is_ok())
    }

    /// Position où reprendre ce fichier (C25), sans l'inscrire aux récents tant qu'aucune image n'a été présentée.
    pub fn resume_target(&self, path: &Path, duration_us: i64) -> Option<i64> {
        self.saved_position(path).and_then(|saved| resume_target_us(saved, duration_us))
    }

    /// Position gardée pour ce fichier, en secondes : connue avant la sonde, pour l'ouvrir directement là (D1).
    pub fn saved_position(&self, path: &Path) -> Option<u32> {
        self.store.as_ref()?.resume_position(path)
    }

    /// Piste audio sans langue gardée pour ce fichier (`track_id > 0`), à côté de la reprise (`resume.dat`).
    pub fn saved_audio_track(&self, path: &Path) -> Option<u32> {
        if !self.preferences().remember_audio {
            return None;
        }
        self.store.as_ref()?.resume_audio_track(path)
    }

    /// Retient la piste audio sans langue pour ce fichier seul (rien d'écrit si la case est décochée, en mode privé,
    /// dossier exclu ou reprise coupée).
    pub fn remember_audio_track(&mut self, path: &Path, track_id: u32, now: u64) {
        if !self.preferences().remember_audio {
            return;
        }
        let Some(store) = self.store.as_mut() else { return };
        if store.save_audio_track(path, track_id, now).is_err() {
            store.report(Event::OperationFailed("resume-audio"));
        }
    }

    /// Efface la piste audio sans langue retenue pour ce fichier (ex. choix ultérieur d'une piste avec langue).
    pub fn clear_audio_track(&mut self, path: &Path) {
        let Some(store) = self.store.as_mut() else { return };
        if store.clear_audio_track(path).is_err() {
            store.report(Event::OperationFailed("resume-audio"));
        }
    }

    /// Le début à passer pour ce fichier, en secondes (lot D-b).
    pub fn intro_start(&self, path: &Path) -> Option<u32> {
        self.store.as_ref()?.intro_start(path)
    }

    /// Le début vient de servir : repousse sa purge.
    pub fn note_intro_used(&mut self, path: &Path, now: u64) {
        let Some(store) = self.store.as_mut() else { return };
        if store.note_intro_used(path, now).is_err() {
            store.report(Event::OperationFailed("intro"));
        }
    }

    /// Ce que le sous-menu du début montre pour ce fichier arrêté à `position_us`.
    pub fn intro_menu(&self, path: &Path, position_us: i64) -> IntroMenu {
        let position_secs = u32::try_from(position_us / MICROS).unwrap_or(0);
        IntroMenu {
            position_secs,
            settable: (intro::MIN_SECS..=intro::MAX_SECS).contains(&position_secs),
            retained: self.intro_start(path),
        }
    }

    /// Retient le début. `Some(true)` : écrit ; `Some(false)` : pour cette session seulement ; `None` : rien retenu.
    pub fn set_intro(&mut self, path: &Path, secs: u32, now: u64) -> Option<bool> {
        let store = self.store.as_mut()?;
        match store.set_intro(path, secs, now) {
            Ok(written) => Some(written),
            Err(StoreError::OutOfRange | StoreError::NotRecordable) => None,
            // La panne peut précéder la mise en mémoire (clé, empreinte) : ne dire que ce qui est vraiment retenu.
            Err(_) => {
                store.report(Event::OperationFailed("intro"));
                (store.intro_start(path) == Some(secs)).then_some(false)
            }
        }
    }

    /// « Ne plus passer le début ». Mêmes valeurs que [`Data::set_intro`].
    pub fn clear_intro(&mut self, path: &Path) -> Option<bool> {
        let store = self.store.as_mut()?;
        match store.clear_intro(path) {
            Ok(written) => Some(written),
            // Retiré de la mémoire mais pas du disque : vrai pour cette session seulement.
            Err(_) => {
                store.report(Event::OperationFailed("intro"));
                store.intro_start(path).is_none().then_some(false)
            }
        }
    }

    /// La première image du fichier vient d'être présentée : il entre dans les récents (C25).
    /// Les échecs du stockage ne gênent pas la lecture : ils ne sont ni affichés ni accompagnés d'un chemin, mais
    /// un événement fixe va au journal.
    pub fn note_presented(&mut self, path: &Path, now: u64) {
        let Some(store) = self.store.as_mut() else { return };
        if store.note_opened(path, now).is_err() {
            store.report(Event::OperationFailed("recent"));
        }
    }

    /// Un fichier vient de démarrer et de présenter une image : il entre dans les récents, et la position où
    /// reprendre est rendue (C25).
    #[cfg(test)]
    pub fn on_started(&mut self, path: &Path, duration_us: i64, now: u64) -> Option<i64> {
        self.note_presented(path, now);
        self.resume_target(path, duration_us)
    }

    /// On quitte un fichier (fermeture, autre fichier, fin du flux) : sa position est gardée ou oubliée.
    pub fn on_leave(&mut self, path: &Path, position_us: i64, duration_us: i64, ended: bool, now: u64) {
        self.on_leave_from(path, position_us, duration_us, ended, IntroFloor::default(), now);
    }

    /// Comme [`Data::on_leave`], pour un fichier ouvert après le début de son dossier.
    pub fn on_leave_from(
        &mut self,
        path: &Path,
        position_us: i64,
        duration_us: i64,
        ended: bool,
        floor: IntroFloor,
        now: u64,
    ) {
        let Some(store) = &mut self.store else { return };
        let leave =
            if floor.is_unwatched(position_us) { Leave::Forget } else { on_leave(position_us, duration_us, ended) };
        let (what, done) = match leave {
            Leave::Keep(secs) => ("resume-save", store.save_position(path, secs, now).map(|_| ())),
            Leave::Forget => ("resume-clear", store.clear_position_only(path)),
        };
        if done.is_err() {
            store.report(Event::OperationFailed(what));
        }
    }

    /// La superposition des retours à l'écran n'a pas pu être créée (C62) : un événement fixe va au journal, sans chemin,
    /// et rien n'est écrit en mode privé. Le lecteur continue sans elle.
    pub fn osd_unavailable(&mut self) {
        if let Some(store) = &self.store {
            store.report(Event::OperationFailed("osd-window"));
        }
    }

    /// La langue choisie n'a pas pu être appliquée : le texte courant reste, l'événement va au journal.
    pub fn language_not_applied(&mut self) {
        if let Some(store) = &self.store {
            store.report(Event::LanguageNotApplied);
        }
    }

    /// Les contrôles multimédia système (2.10, C101) n'ont pas pu être initialisés : événement fixe au journal,
    /// jamais écrit en mode privé.
    pub fn smtc_unavailable(&mut self) {
        if let Some(store) = &self.store {
            store.report(Event::SmtcUnavailable);
        }
    }

    /// Des sous-titres ont atteint un plafond : son nom fixe va au journal (ni fichier ni texte), jamais en mode privé.
    pub fn subtitle_limit(&mut self, limit: &'static str) {
        if let Some(store) = &self.store {
            store.report(Event::SubtitleLimit(limit));
        }
    }

    /// Trace une tentative de reparation des droits du confinement (V2) : identifiant fixe uniquement,
    /// jamais de chemin ni de donnee personnelle, jamais ecrit en mode prive.
    pub fn sandbox_repair_event(&mut self, outcome: &'static str) {
        if let Some(store) = &self.store {
            store.report(Event::SandboxRepair(outcome));
        }
    }
}

#[cfg(windows)]
impl Data {
    /// Instance unique (2.2) : l'événement fixe de C54 ou C55 va au journal, jamais en mode privé, jamais avec un chemin.
    pub fn instance_notice(&mut self, notice: crate::single::Notice) {
        if let Some(store) = &self.store {
            store.report(match notice {
                crate::single::Notice::NotJoined => Event::InstanceNotJoined,
                crate::single::Notice::PipeRefused => Event::InstancePipeRefused,
            });
        }
    }
}

fn saved(outcome: SaveOutcome) -> Saved {
    match outcome {
        SaveOutcome::Written => Saved::Written,
        SaveOutcome::NotWritten(NotWritten::PrivateMode) => Saved::NotSaved(NotSaved::PrivateMode),
        SaveOutcome::NotWritten(NotWritten::FaultyFileKept) => Saved::NotSaved(NotSaved::FaultyFile),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Heure fixe des tests (secondes Unix, janvier 2027).
    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 24 * 3600;
    const SECOND: i64 = 1_000_000;
    const DURATION: i64 = 600 * SECOND;
    /// Chemin fictif : son nom est un marqueur qu'aucun fichier de données ni message ne doit contenir en clair
    /// (hors liste des récents, qui le contient par nature).
    const MARKER: &str = "ZZ-TEST-film-secret";

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("utsushi-data-test-{}-{n}", std::process::id())).join("Utsushi"))
        }

        pub(crate) fn data(&self, now: u64) -> Data {
            Data::new(Store::open(self.0.clone(), now))
        }

        pub(crate) fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.0)
                .map(|dir| dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            names.sort();
            names
        }

        pub(crate) fn read(&self, name: &str) -> Vec<u8> {
            fs::read(self.0.join(name)).expect("lecture")
        }

        pub(crate) fn put(&self, name: &str, bytes: &[u8]) {
            fs::create_dir_all(&self.0).expect("dossier");
            fs::write(self.0.join(name), bytes).expect("écriture");
        }
    }

    /// Un chemin fictif du système où tournent les essais.
    fn video(name: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { r"C:\Videos" } else { "/Videos" }).join(name)
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Some(root) = self.0.parent() {
                let _ = fs::remove_dir_all(root);
            }
        }
    }

    fn film() -> PathBuf {
        video(&format!("{MARKER}.mp4"))
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        let lower: Vec<u8> = haystack.iter().map(u8::to_ascii_lowercase).collect();
        lower.windows(needle.len()).any(|w| w == needle.to_ascii_lowercase().as_bytes())
    }

    // --- Échecs signalés au journal, sans chemin (C29) ---

    /// Un chemin avec un caractère de contrôle : le stockage refuse de l'enregistrer.
    fn unrecordable() -> PathBuf {
        video(&format!("{MARKER}\n.mp4"))
    }

    fn log_text(dir: &TempDir) -> String {
        String::from_utf8_lossy(&dir.read("utsushi.log")).into_owned()
    }

    #[test]
    fn given_a_recent_file_that_cannot_be_recorded_when_it_starts_then_a_fixed_event_is_logged_without_the_path() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        // Un caractère de contrôle : le stockage refuse ce chemin (le fichier se lit quand même).
        let hostile = unrecordable();
        assert_eq!(data.on_started(&hostile, DURATION, NOW), None);
        let log = log_text(&dir);
        assert!(log.contains("operation-failed recent"), "{log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");
    }

    #[test]
    fn given_a_position_that_cannot_be_written_when_the_file_is_left_then_a_fixed_event_is_logged() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        // Un dossier à la place du fichier de reprise : l'écriture atomique échoue.
        fs::create_dir_all(dir.0.join("resume.dat")).expect("dossier");
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        let log = log_text(&dir);
        assert!(log.contains("operation-failed resume-save"), "{log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");
    }

    #[test]
    fn given_a_language_that_cannot_be_applied_when_reported_then_a_fixed_event_is_logged_and_nothing_in_private_mode()
    {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.language_not_applied();
        assert!(log_text(&dir).contains("language-not-applied"));

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.language_not_applied();
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    #[cfg(windows)]
    #[test]
    fn given_the_two_single_instance_notices_when_reported_then_fixed_events_are_logged_and_nothing_in_private_mode() {
        use crate::single::Notice;
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.instance_notice(Notice::NotJoined);
        data.instance_notice(Notice::PipeRefused);
        let log = log_text(&dir);
        assert!(log.contains("instance-not-joined") && log.contains("instance-pipe-refused"), "{log}");
        assert!(!log.contains("ZZ") && !log.contains(".mp4") && !log.contains("\\"), "aucun chemin : {log}");

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.instance_notice(Notice::NotJoined);
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    #[test]
    fn given_an_overlay_that_cannot_be_created_when_reported_then_a_fixed_event_is_logged_without_a_path_or_in_private_mode()
     {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.osd_unavailable();
        let log = log_text(&dir);
        assert!(log.contains("operation-failed osd-window"), "C62 : {log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.osd_unavailable();
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    #[test]
    fn given_smtc_unavailable_when_reported_then_a_fixed_event_is_logged_without_a_path_or_in_private_mode() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.smtc_unavailable();
        let log = log_text(&dir);
        assert!(log.contains("smtc-unavailable"), "C101 : {log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.smtc_unavailable();
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    #[test]
    fn given_a_subtitle_cap_when_reported_then_only_its_name_is_logged_and_nothing_in_private_mode() {
        let dir = TempDir::new();
        dir.data(NOW).subtitle_limit("events");
        let log = log_text(&dir);
        assert!(log.contains("subtitle-limit events"), "journal : {log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.subtitle_limit("tags");
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    #[test]
    fn given_sandbox_repair_event_when_reported_then_fixed_code_is_logged_without_path_or_in_private_mode() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.sandbox_repair_event("repaired");
        data.sandbox_repair_event("rollback-failed");
        let log = log_text(&dir);
        assert!(log.contains("sandbox-repair repaired"), "journal : {log}");
        assert!(log.contains("sandbox-repair rollback-failed"), "journal : {log}");
        assert!(!contains(log.as_bytes(), MARKER), "C29 : le journal ne porte aucun chemin");

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        private.sandbox_repair_event("repaired");
        assert!(!quiet.names().contains(&"utsushi.log".to_owned()), "mode privé : rien n'est écrit, journal compris");
    }

    // --- Politique de reprise (C25) ---

    #[test]
    fn given_a_saved_position_when_the_file_starts_then_playback_resumes_there_unless_it_is_too_close_to_an_end() {
        assert_eq!(resume_target_us(120, DURATION), Some(120 * SECOND));
        assert_eq!(resume_target_us(RESUME_MIN_SECS, DURATION), Some(5 * SECOND));
        assert_eq!(resume_target_us(RESUME_MIN_SECS - 1, DURATION), None, "début : rien à reprendre");
        assert_eq!(resume_target_us(595, DURATION), Some(595 * SECOND), "5 s avant la fin : encore proposé");
        assert_eq!(resume_target_us(596, DURATION), None, "à moins de 5 s de la fin");
        assert_eq!(resume_target_us(120, 60 * SECOND), None, "fichier devenu plus court que la position gardée");
        assert_eq!(resume_target_us(120, 0), None);
        assert_eq!(resume_target_us(120, -1), None);
    }

    #[test]
    fn given_a_position_when_the_file_is_left_then_it_is_kept_only_in_the_middle_of_the_video() {
        assert_eq!(on_leave(120 * SECOND, DURATION, false), Leave::Keep(120));
        assert_eq!(on_leave(120_900_000, DURATION, false), Leave::Keep(120), "secondes entières");
        assert_eq!(on_leave(3 * SECOND, DURATION, false), Leave::Forget, "au début");
        assert_eq!(on_leave(596 * SECOND, DURATION, false), Leave::Forget, "à la fin");
        assert_eq!(on_leave(120 * SECOND, DURATION, true), Leave::Forget, "fin du flux atteinte");
        assert_eq!(on_leave(120 * SECOND, 0, false), Leave::Forget, "durée inconnue");
        assert_eq!(on_leave(-5, DURATION, false), Leave::Forget);
        let week = i64::from(MAX_POSITION_SECS) * SECOND;
        assert_eq!(on_leave(week + 60 * SECOND, week * 2, false), Leave::Forget, "au-delà de la borne du stockage");
    }

    // --- Fenêtre (sous-lot 2.6) : C87, C89 ---

    fn placement() -> WindowPlacement {
        WindowPlacement { x: -1920, y: 40, width: 1280, height: 720 }
    }

    #[test]
    fn given_the_window_settings_of_the_panel_when_translated_then_both_boxes_are_known_and_other_values_are_refused() {
        assert_eq!(Change::from_panel("always-on-top", 1), Some(Change::AlwaysOnTop(true)));
        assert_eq!(Change::from_panel("always-on-top", 0), Some(Change::AlwaysOnTop(false)));
        assert_eq!(Change::from_panel("start-fullscreen", 1), Some(Change::StartFullscreen(true)));
        assert_eq!(Change::from_panel("magnetic-edges", 0), Some(Change::MagneticEdges(false)));
        assert_eq!(Change::from_panel("magnetic-edges", 1), Some(Change::MagneticEdges(true)));
        assert_eq!(Change::from_panel("magnetic-edges", 2), None);
        for (name, value) in [("always-on-top", 2), ("start-fullscreen", -1), ("window-zoom", 1), ("zoom", 1)] {
            assert_eq!(Change::from_panel(name, value), None, "{name} {value}");
        }
    }

    #[test]
    fn given_always_on_top_chosen_when_the_player_is_relaunched_then_it_is_found_and_private_mode_keeps_it_in_memory_only()
     {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.apply(Change::AlwaysOnTop(true)), Saved::Written);
        assert_eq!(data.apply(Change::StartFullscreen(true)), Saved::Written);
        let again = dir.data(NOW).preferences();
        assert!(again.always_on_top && again.start_fullscreen);

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        assert_eq!(private.apply(Change::AlwaysOnTop(true)), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(private.preferences().always_on_top, "appliqué à la session");
        assert!(quiet.names().is_empty(), "mode privé : rien n'est écrit {:?}", quiet.names());
    }

    #[test]
    fn c87_given_the_private_mode_when_the_window_is_moved_then_closed_then_nothing_is_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Private(true));
        assert!(!data.remember_window(placement()));
        assert!(dir.names().is_empty(), "{:?}", dir.names());
    }

    #[test]
    fn given_no_data_folder_when_the_window_is_closed_then_nothing_is_written_and_nothing_fails() {
        let mut data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
        assert!(data.storage_unavailable());
        assert!(!data.remember_window(placement()));
    }

    #[test]
    fn given_the_first_use_acknowledged_when_the_window_is_closed_then_its_place_is_kept_for_the_next_start_and_only_when_it_changed()
     {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert!(!data.remember_window(placement()), "avant l'acquittement du message de première utilisation");
        assert!(dir.names().is_empty());
        data.acknowledge_first_use();
        assert_eq!(dir.data(NOW).preferences().window, Some(placement()), "l'acquittement écrit la place retenue");
        let before = dir.read("preferences.toml");
        assert!(!data.remember_window(placement()), "même place : rien à réécrire");
        assert_eq!(dir.read("preferences.toml"), before);
        let moved = WindowPlacement { x: 10, ..placement() };
        assert!(data.remember_window(moved));
        assert_eq!(dir.data(NOW).preferences().window, Some(moved));
    }

    #[test]
    fn c89_given_the_preference_or_the_command_line_when_the_player_starts_then_it_opens_in_fullscreen_and_the_command_line_wins()
     {
        let on = Preferences { start_fullscreen: true, ..Preferences::default() };
        let off = Preferences::default();
        assert!(starts_fullscreen(false, &on), "la préférence suffit");
        assert!(
            starts_fullscreen(true, &off),
            "la ligne de commande suffit : --fullscreen l'emporte sur une case décochée"
        );
        assert!(starts_fullscreen(true, &on));
        assert!(!starts_fullscreen(false, &off));
    }

    // --- Réglages du panneau (C31) ---

    #[test]
    fn given_the_panel_values_when_translated_then_each_known_setting_is_found_and_the_rest_is_refused() {
        assert_eq!(Change::from_panel("language", 1), Some(Change::Language(Language::French)));
        assert_eq!(Change::from_panel("theme", 2), Some(Change::Theme(Theme::HighContrast)));
        assert_eq!(Change::from_panel("matrix", 1), Some(Change::Color(ColorChoice::Bt601)));
        assert_eq!(Change::from_panel("resume", 0), Some(Change::Resume(false)));
        assert_eq!(Change::from_panel("recents", 1), Some(Change::Recents(true)));
        assert_eq!(Change::from_panel("private", 1), Some(Change::Private(true)));
        for (name, value) in [("language", 3), ("theme", -1), ("matrix", 9), ("resume", 2), ("volume", 0), ("", 0)] {
            assert_eq!(Change::from_panel(name, value), None, "{name} {value}");
        }
    }

    #[test]
    fn given_the_subtitle_panel_values_when_translated_then_each_choice_is_found_and_the_rest_is_refused() {
        use utsushi_store::prefs::{
            SubtitleBackColor, SubtitleFill, SubtitleLanguage, SubtitlePosition, SubtitleTextColor,
        };
        assert_eq!(Change::from_panel("sub-size", 35), Some(Change::SubtitleSize(35)));
        assert_eq!(Change::from_panel("sub-size", 100), Some(Change::SubtitleSize(100)));
        assert_eq!(Change::from_panel("sub-color", 1), Some(Change::SubtitleColor(SubtitleTextColor::Yellow)));
        assert_eq!(Change::from_panel("sub-fill", 0), Some(Change::SubtitleFill(SubtitleFill::None)));
        assert_eq!(Change::from_panel("sub-back", 3), Some(Change::SubtitleBack(SubtitleBackColor::White)));
        assert_eq!(Change::from_panel("sub-position", 0), Some(Change::SubtitlePosition(SubtitlePosition::Top)));
        assert_eq!(Change::from_panel("sub-margin", 30), Some(Change::SubtitleMargin(30)));
        assert_eq!(Change::from_panel("sub-respect", 1), Some(Change::SubtitleRespect(true)));
        assert_eq!(Change::from_panel("sub-language", 0), Some(Change::SubtitleLanguage(None)));
        assert_eq!(
            Change::from_panel("sub-language", 3),
            Some(Change::SubtitleLanguage(Some(SubtitleLanguage::JAPANESE)))
        );
        assert_eq!(Change::from_panel("sub-reset", 0), Some(Change::SubtitleReset));
        // Hors choix ou hors bornes : refusé, rien ne change.
        for (name, value) in [
            ("sub-size", 29),
            ("sub-size", 101),
            ("sub-size", -1),
            ("sub-size", i32::MAX),
            ("sub-color", 4),
            ("sub-fill", 3),
            ("sub-back", -1),
            ("sub-position", 2),
            ("sub-margin", 31),
            ("sub-margin", -1),
            ("sub-respect", 2),
            ("sub-language", 7),
            ("sub-language", -1),
            ("sub-inconnu", 0),
        ] {
            assert_eq!(Change::from_panel(name, value), None, "{name} {value}");
        }
    }

    #[test]
    fn given_a_subtitle_style_when_changed_then_it_is_written_and_found_again_and_reset_restores_the_defaults() {
        use utsushi_store::prefs::{SubtitleLanguage, SubtitleStyle, SubtitleTextColor};
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        assert_eq!(data.apply(Change::SubtitleSize(70)), Saved::Written);
        assert_eq!(data.apply(Change::SubtitleColor(SubtitleTextColor::Cyan)), Saved::Written);
        assert_eq!(data.apply(Change::SubtitleLanguage(Some(SubtitleLanguage::FRENCH))), Saved::Written);
        let again = dir.data(NOW + DAY).preferences();
        assert_eq!((again.subtitle.size, again.subtitle.color), (70, SubtitleTextColor::Cyan));
        assert_eq!(again.subtitle_language, Some(SubtitleLanguage::FRENCH));
        // « Réinitialiser le style » : le style revient au défaut, la langue préférée et les autres réglages restent.
        assert_eq!(data.apply(Change::SubtitleReset), Saved::Written);
        let reset = dir.data(NOW + DAY).preferences();
        assert_eq!(reset.subtitle, SubtitleStyle::default());
        assert_eq!(reset.subtitle_language, Some(SubtitleLanguage::FRENCH));
    }

    #[test]
    fn given_the_private_mode_when_the_subtitle_style_changes_then_it_applies_but_nothing_is_written() {
        use utsushi_store::prefs::SubtitleLanguage;
        let dir = TempDir::new();
        dir.put("preferences.toml", b"version = 3\nprivate_mode = true\n");
        let before = dir.read("preferences.toml");
        let mut data = dir.data(NOW);
        assert_eq!(data.apply(Change::SubtitleSize(90)), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(
            data.apply(Change::SubtitleLanguage(Some(SubtitleLanguage::ENGLISH))),
            Saved::NotSaved(NotSaved::PrivateMode)
        );
        assert_eq!(data.preferences().subtitle.size, 90, "appliqué à la session");
        assert_eq!(dir.read("preferences.toml"), before, "mode privé : rien n'est écrit");
    }

    fn french_full() -> SubtitlePick {
        use utsushi_store::prefs::{SubtitleKind, SubtitleLanguage};
        SubtitlePick::Track(SubtitleLanguage::FRENCH, SubtitleKind::Full)
    }

    fn remembered(prefs: Preferences) -> (Option<&'static str>, Option<bool>) {
        let code = prefs.subtitle_language.map(|language| match language.code() {
            "fra" => "fra",
            "eng" => "eng",
            _ => "autre",
        });
        (code, prefs.subtitle_choice.map(|choice| choice.shown))
    }

    /// S1, S3, S16 : le choix est écrit et retrouvé ; « Désactivés » garde la langue ; « Réinitialiser » efface tout.
    #[test]
    fn given_a_subtitle_choice_when_remembered_then_it_is_written_found_again_and_erased_by_reset() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        data.remember_subtitles(french_full(), false);
        assert_eq!(remembered(dir.data(NOW + DAY).preferences()), (Some("fra"), Some(true)));
        data.remember_subtitles(SubtitlePick::Off, false);
        assert_eq!(remembered(dir.data(NOW + DAY).preferences()), (Some("fra"), Some(false)));
        let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
        assert!(text.contains("subtitle_kind = \"full\"") && !text.contains("ZZ-TEST"), "{text}");
        assert!(data.reset(NOW));
        assert_eq!(remembered(data.preferences()), (None, None));
    }

    /// S10 (droits) : mode privé, dossier exclu ou préférences refusées : retenu en mémoire, fichier inchangé octet pour
    /// octet, même après un autre réglage écrit.
    #[test]
    fn given_a_place_where_nothing_may_be_written_when_chosen_then_it_stays_in_memory_only() {
        for (label, file, excluded) in [
            ("privé", "version = 4\nprivate_mode = true\n", false),
            ("dossier exclu", "version = 4\ntheme = \"light\"\n", true),
            ("fichier refusé", "version = 4\ninconnu = 1\n", false),
        ] {
            let dir = TempDir::new();
            dir.put("preferences.toml", file.as_bytes());
            let before = dir.read("preferences.toml");
            let mut data = dir.data(NOW);
            data.remember_subtitles(french_full(), excluded);
            assert_eq!(remembered(data.preferences()), (Some("fra"), Some(true)), "{label} : le suivant l'affiche");
            assert_eq!(dir.read("preferences.toml"), before, "{label}");
            data.apply(Change::Theme(Theme::HighContrast));
            let after = String::from_utf8(dir.read("preferences.toml")).expect("texte");
            assert!(!after.contains("subtitle_"), "{label} : le choix de session ne fuit pas\n{after}");
        }
    }

    /// S10 : un choix fait dans un dossier exclu n'est pas écrit avec le choix suivant.
    #[test]
    fn given_a_session_only_choice_when_a_writable_off_follows_then_the_private_language_is_not_written() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"version = 4\n");
        let mut data = dir.data(NOW);
        data.remember_subtitles(french_full(), true);
        data.remember_subtitles(SubtitlePick::Off, false);
        assert_eq!(remembered(dir.data(NOW).preferences()), (None, Some(false)));
    }

    /// S11 et panneau : case décochée, rien n'est retenu et le choix est retiré ; choisir une langue vaut « affichés,
    /// piste complète » ; « Aucune préférence » ne retient plus rien à afficher.
    #[test]
    fn given_the_panel_when_the_box_or_the_language_change_then_the_choice_follows() {
        use utsushi_store::prefs::SubtitleLanguage;
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::SubtitleLanguage(Some(SubtitleLanguage::ENGLISH)));
        assert_eq!(remembered(data.preferences()), (Some("eng"), Some(true)));
        data.apply(Change::SubtitleLanguage(None));
        assert_eq!(remembered(data.preferences()), (None, None));
        data.remember_subtitles(french_full(), false);
        assert_eq!(Change::from_panel("sub-remember", 0), Some(Change::SubtitleRemember(false)));
        data.apply(Change::SubtitleRemember(false));
        assert_eq!(remembered(data.preferences()), (Some("fra"), None));
        let before = dir.read("preferences.toml");
        data.remember_subtitles(SubtitlePick::Off, false);
        assert_eq!(dir.read("preferences.toml"), before, "case décochée : rien n'est écrit");
        data.apply(Change::SubtitleLanguage(Some(SubtitleLanguage::ENGLISH)));
        assert_eq!(remembered(data.preferences()), (Some("eng"), None));
    }

    /// GIVEN la case « Retenir la langue audio » cochee hors mode prive WHEN l'utilisateur choisit `eng`
    /// THEN `audio_language = "eng"` est ecrit et retrouve a la reouverture ; mode prive, dossier exclu ou case
    /// decochee n'ecrivent rien.
    #[test]
    fn given_audio_language_choice_when_remembered_then_written_only_when_allowed() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        data.remember_audio_language(SubtitleLanguage::ENGLISH, false);
        assert_eq!(dir.data(NOW + DAY).preferences().audio_language, Some(SubtitleLanguage::ENGLISH));
        let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
        assert!(text.contains("audio_language = \"eng\"\n") && !text.contains("ZZ-TEST"), "{text}");

        // Case decochee : oublie la langue retenue et n'ecrit plus rien.
        assert_eq!(Change::from_panel("audio-remember", 0), Some(Change::AudioRemember(false)));
        data.apply(Change::AudioRemember(false));
        assert_eq!(data.preferences().audio_language, None);
        assert!(!data.preferences().remember_audio);
        let before = dir.read("preferences.toml");
        data.remember_audio_language(SubtitleLanguage::FRENCH, false);
        assert_eq!(dir.read("preferences.toml"), before, "case decochee : rien n'est ecrit");
        assert_eq!(data.preferences().audio_language, None);

        // Mode prive, dossier exclu, preferences refusees : rien n'est ecrit sur disque.
        for (label, file, excluded) in [
            ("prive", "version = 4\nprivate_mode = true\n", false),
            ("dossier exclu", "version = 4\ntheme = \"light\"\n", true),
            ("fichier refuse", "version = 4\ninconnu = 1\n", false),
        ] {
            let dir = TempDir::new();
            dir.put("preferences.toml", file.as_bytes());
            let before = dir.read("preferences.toml");
            let mut data = dir.data(NOW);
            data.remember_audio_language(SubtitleLanguage::ENGLISH, excluded);
            assert_eq!(data.preferences().audio_language, Some(SubtitleLanguage::ENGLISH), "{label}");
            assert_eq!(dir.read("preferences.toml"), before, "{label}");
            data.apply(Change::Theme(Theme::HighContrast));
            let after = String::from_utf8(dir.read("preferences.toml")).expect("texte");
            assert!(!after.contains("audio_language"), "{label} : ne doit pas fuir\n{after}");
        }
    }

    /// Criteres 1, 2, 3, 4 (Data) : piste audio sans langue retenue par fichier a cote de resume.dat,
    /// survit a une fermeture < 5s, n'affecte pas un autre fichier ni la langue globale, et disparait a l'effacement.
    #[test]
    fn given_unlabelled_audio_track_in_data_when_left_and_reopened_then_scoped_to_file_and_cleared_with_history() {
        let dir = TempDir::new();
        let file_a = std::path::Path::new(r"C:\ZZ-TEST\sans-langue-a.mkv");
        let file_b = std::path::Path::new(r"C:\ZZ-TEST\sans-langue-b.mkv");

        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        data.remember_audio_language(SubtitleLanguage::ENGLISH, false);
        data.remember_audio_track(file_a, 4, NOW);
        // Fermeture apres 2 s (< 5 s = Leave::Forget pour la position) : la piste audio du fichier reste.
        data.on_leave(file_a, 2_000_000, 120_000_000, false, NOW + 2);
        drop(data);

        let mut reopened = dir.data(NOW + 60);
        assert_eq!(reopened.saved_audio_track(file_a), Some(4));
        assert_eq!(reopened.saved_position(file_a), None);
        assert_eq!(reopened.saved_audio_track(file_b), None);
        assert_eq!(reopened.preferences().audio_language, Some(SubtitleLanguage::ENGLISH));

        // Effacer l'historique supprime aussi la piste retenue.
        assert!(reopened.erase_history());
        assert_eq!(reopened.saved_audio_track(file_a), None);
    }

    /// Point 1 (Data) : GIVEN la case retenir decochee WHEN on choisit une piste sans langue THEN rien n'est ecrit ;
    /// GIVEN une piste deja retenue et une position WHEN on decoche la case THEN la piste disparait du disque sans
    /// perdre la position de reprise.
    #[test]
    fn given_remember_audio_unchecked_when_saving_or_reading_audio_track_then_ignored_and_cleared_on_disk() {
        let dir = TempDir::new();
        let file_a = std::path::Path::new(r"C:\ZZ-TEST\decoche-data-a.mkv");
        let file_b = std::path::Path::new(r"C:\ZZ-TEST\decoche-data-b.mkv");

        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        data.on_leave(file_a, 180 * SECOND, DURATION, false, NOW + 10);
        data.remember_audio_track(file_a, 4, NOW + 20);
        assert_eq!(data.saved_audio_track(file_a), Some(4));
        assert_eq!(data.saved_position(file_a), Some(180));

        // Decocher la case efface la piste sans langue mais conserve la position de reprise.
        data.apply(Change::AudioRemember(false));
        assert_eq!(data.saved_audio_track(file_a), None);
        assert_eq!(data.saved_position(file_a), Some(180));

        // Tant que la case est decochee, choisir une piste sans langue n'ecrit rien.
        data.remember_audio_track(file_b, 3, NOW + 30);
        assert_eq!(data.saved_audio_track(file_b), None);
        drop(data);

        // A la reouverture, la piste reste effacee meme si la case est recochee, et la position est intacte.
        let mut reopened = dir.data(NOW + 60);
        assert_eq!(reopened.saved_audio_track(file_a), None);
        assert_eq!(reopened.saved_audio_track(file_b), None);
        assert_eq!(reopened.saved_position(file_a), Some(180));
        reopened.apply(Change::AudioRemember(true));
        assert_eq!(reopened.saved_audio_track(file_a), None);
        assert_eq!(reopened.saved_audio_track(file_b), None);
    }

    #[test]
    fn given_a_first_run_when_the_player_starts_then_the_defaults_apply_and_no_file_exists() {
        let dir = TempDir::new();
        let data = dir.data(NOW);
        let prefs = data.preferences();
        assert_eq!(prefs, Preferences::default());
        assert!(prefs.resume && prefs.recents && !prefs.private_mode);
        assert!(data.first_use_pending() && data.fault().is_none());
        assert!(dir.names().is_empty(), "ouvrir ne crée rien : {:?}", dir.names());
    }

    #[test]
    fn given_settings_changed_when_the_player_is_relaunched_then_the_choices_are_found() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        for change in [
            Change::Language(Language::English),
            Change::Theme(Theme::Light),
            Change::Color(ColorChoice::Bt709),
            Change::Resume(false),
            Change::Recents(false),
        ] {
            assert_eq!(data.apply(change), Saved::Written, "{change:?}");
        }
        let again = dir.data(NOW + DAY).preferences();
        assert_eq!(again.language, Language::English);
        assert_eq!(again.theme, Theme::Light);
        assert_eq!(again.color_matrix, ColorChoice::Bt709);
        assert!(!again.resume && !again.recents && !again.private_mode);
    }

    #[test]
    fn given_the_private_mode_when_settings_change_then_nothing_is_written_and_the_user_is_told() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.apply(Change::Private(true)), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(data.is_private());
        assert_eq!(data.apply(Change::Theme(Theme::Light)), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(data.preferences().theme, Theme::Light, "appliqué à la session");
        let _ = data.on_started(&film(), DURATION, NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        assert!(dir.names().is_empty(), "mode privé : aucun fichier, trouvé {:?}", dir.names());
        assert!(!data.recents_enabled() && data.recents().is_empty());
        assert_eq!(PanelNote::from(Saved::NotSaved(NotSaved::PrivateMode)), PanelNote::PrivateNotKept);
    }

    #[test]
    fn given_the_private_mode_left_when_a_setting_changes_then_the_current_settings_are_written_again() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Private(true));
        data.apply(Change::Theme(Theme::Light));
        assert_eq!(data.apply(Change::Private(false)), Saved::Written);
        assert_eq!(dir.data(NOW).preferences().theme, Theme::Light);
    }

    // --- Premier lancement (C25) ---

    #[test]
    fn given_the_first_use_message_when_acknowledged_then_the_file_is_written_and_the_message_never_returns() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert!(data.first_use_pending());
        assert_eq!(data.acknowledge_first_use(), Saved::Written);
        assert!(!data.first_use_pending());
        assert_eq!(dir.names(), ["preferences.toml"]);
        assert!(!dir.data(NOW + DAY).first_use_pending());
    }

    #[test]
    fn given_the_first_use_message_in_private_mode_when_acknowledged_then_nothing_is_written_and_it_comes_back() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Private(true));
        assert_eq!(data.acknowledge_first_use(), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(dir.names().is_empty());
        assert!(dir.data(NOW + DAY).first_use_pending());
    }

    // --- Lecture : récents et reprise (C25 à C28) ---

    #[test]
    fn given_a_default_install_when_a_file_is_played_and_closed_then_resume_and_recent_are_kept_without_a_clear_path() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.on_started(&film(), DURATION, NOW), None, "première fois : pas de reprise");
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 150);
        let mut names = dir.names();
        names.sort();
        assert_eq!(names, ["recent.dat", "resume.dat", "resume.key"]);
        assert!(!contains(&dir.read("resume.dat"), MARKER), "C27 : aucun nom en clair dans la reprise");
        assert!(!contains(&dir.read("resume.key"), MARKER));
        let mut again = dir.data(NOW + DAY);
        let recents = again.recents();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].name, format!("{MARKER}.mp4"));
        assert_eq!(recents[0].path, film());
        assert_eq!(again.on_started(&film(), DURATION, NOW + DAY), Some(120 * SECOND), "reprise à l'ouverture");
    }

    /// Avant « Compris », un volume ou un choix de sous-titres changé ne crée pas le fichier : le message revient.
    /// Acquitté ensuite dans la même session, les changements sont enregistrés.
    #[test]
    fn given_the_first_use_message_when_volume_or_subtitles_change_then_no_file_until_acknowledged() {
        let english = SubtitleLanguage::from_code("eng").expect("langue");
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.remember_volume(40);
        data.remember_subtitles(SubtitlePick::Track(english, SubtitleKind::Sdh), false);
        assert!(dir.names().is_empty(), "{:?}", dir.names());
        assert_eq!(data.preferences().volume, 40, "le réglage vaut pour la session");
        assert!(dir.data(NOW + DAY).first_use_pending());

        data.acknowledge_first_use();
        let again = dir.data(NOW + DAY);
        assert!(!again.first_use_pending());
        assert_eq!(again.preferences().volume, 40);
        assert_eq!(again.preferences().subtitle_language, Some(english));
        assert!(again.preferences().subtitle_choice.is_some_and(|choice| choice.kind == SubtitleKind::Sdh));
    }

    /// Un choix fait dans le panneau avant « Compris » est explicite : il est écrit et relu au lancement suivant.
    #[test]
    fn given_history_turned_off_in_the_panel_before_the_first_use_message_is_acknowledged_then_it_is_read_back() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert!(data.first_use_pending());
        assert_eq!(data.apply(Change::Resume(false)), Saved::Written);
        assert_eq!(data.apply(Change::Recents(false)), Saved::Written);

        let again = dir.data(NOW + DAY);
        assert!(!again.first_use_pending());
        assert!(!again.preferences().resume && !again.preferences().recents);
    }

    /// Ouvert à la reprise et quitté avant toute position annoncée : la position gardée reste ; rien en mode privé.
    #[test]
    fn given_a_resumed_file_left_before_its_first_position_then_the_saved_position_stays_and_nothing_in_private_mode() {
        let mut model = utsushi_ui::Model::new(utsushi_ui::ActionTable::standard().expect("actions"));
        model.opening();
        model.started_at(DURATION, 30 * SECOND);

        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.on_leave(&film(), model.position_us(), model.duration_us(), model.is_ended(), NOW);
        assert_eq!(data.on_started(&film(), DURATION, NOW + 1), Some(30 * SECOND));

        let quiet = TempDir::new();
        let mut private = quiet.data(NOW);
        private.apply(Change::Private(true));
        let before = quiet.names();
        private.on_leave(&film(), model.position_us(), model.duration_us(), model.is_ended(), NOW);
        assert_eq!(quiet.names(), before);
        assert!(!before.contains(&"resume.dat".to_owned()));
    }

    // --- Début retenu par dossier (lot D-b) ---

    fn set_intro(data: &mut Data, secs: u32, now: u64) -> bool {
        data.set_intro(&film(), secs, now).expect("début")
    }

    #[test]
    fn given_a_position_when_the_intro_menu_is_built_then_only_0_01_to_5_00_can_be_retained() {
        let dir = TempDir::new();
        let data = dir.data(NOW);
        let menu = |position_us| data.intro_menu(&film(), position_us);
        assert_eq!((menu(42 * SECOND + 900_000).position_secs, menu(42 * SECOND).retained), (42, None));
        for (secs, settable) in [(0, false), (1, true), (2, true), (300, true), (301, false)] {
            assert_eq!(menu(secs * SECOND).settable, settable, "D8 : {secs} s");
        }
        assert!(!menu(-SECOND).settable);
    }

    /// GIVEN un début de 2 s retenu WHEN une autre vidéo du dossier s'ouvre THEN elle démarre à 2 s.
    #[test]
    fn given_a_2s_intro_retained_when_another_video_of_the_folder_opens_then_it_starts_at_2_seconds() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.set_intro(&film(), 2, NOW), Some(true));
        let reopened = dir.data(NOW + DAY);
        let another = video("ZZ-TEST-episode-2.mp4");
        assert_eq!(reopened.intro_start(&another), Some(2));
        assert_eq!(intro_target_us(2, DURATION), Some(2 * SECOND));
    }

    /// GIVEN un début de 2 s et une vidéo quittée à 4 s THEN aucune reprise n'est gardée ; à la réouverture, départ à 2 s.
    #[test]
    fn given_a_2s_intro_when_the_video_is_left_at_4s_then_no_resume_is_kept_and_reopening_starts_at_2s() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.set_intro(&film(), 2, NOW), Some(true));
        let floor = IntroFloor::opened_at(2 * SECOND, true);
        data.on_leave_from(&film(), 4 * SECOND, DURATION, false, floor, NOW + 1);
        assert_eq!(data.saved_position(&film()), None);
        let reopened = dir.data(NOW + 2);
        assert_eq!(reopened.saved_position(&film()), None);
        assert_eq!(reopened.intro_start(&film()), Some(2));
        assert_eq!(intro_target_us(reopened.intro_start(&film()).expect("début"), DURATION), Some(2 * SECOND));
    }

    /// GIVEN le mode privé ou un dossier exclu WHEN le début change d'une seconde THEN rien n'est écrit sur le disque.
    #[test]
    fn given_private_mode_or_an_excluded_folder_when_the_intro_changes_by_one_second_then_nothing_is_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.set_intro(&film(), 2, NOW), Some(true));
        let before = (dir.names(), dir.read("intro.dat"));
        data.apply(Change::Private(true));
        assert_eq!(data.set_intro(&film(), 3, NOW + 1), Some(false), "privé : session seule");
        data.note_intro_used(&film(), NOW + 2);
        assert_eq!((dir.names(), dir.read("intro.dat")), before, "mode privé : rien d'écrit");

        let excluded_dir = TempDir::new();
        let (folder, file) = excluded_folder(&excluded_dir);
        let mut data = excluded_dir.data(NOW);
        assert_eq!(data.set_intro(&file, 2, NOW), Some(true));
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::Added);
        let before = (excluded_dir.names(), excluded_dir.read("intro.dat"));
        assert_eq!(data.set_intro(&file, 1, NOW + 1), Some(false), "exclu : session seule");
        data.note_intro_used(&file, NOW + 2);
        assert_eq!((excluded_dir.names(), excluded_dir.read("intro.dat")), before, "dossier exclu : rien d'écrit");
    }

    #[test]
    fn given_a_retained_intro_when_it_is_forgotten_then_it_leaves_the_disk() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        set_intro(&mut data, 42, NOW);
        assert_eq!(data.intro_menu(&film(), 0).retained, Some(42));
        assert_eq!(data.clear_intro(&film()), Some(true));
        assert_eq!((data.intro_start(&film()), dir.data(NOW).intro_start(&film())), (None, None), "D9");
        assert!(!dir.names().contains(&"intro.dat".to_owned()));
    }

    #[test]
    fn given_private_mode_when_the_menu_is_used_then_it_shows_and_changes_the_session_value_only() {
        let dir = TempDir::new();
        assert!(set_intro(&mut dir.data(NOW), 42, NOW));
        let mut private = dir.data(NOW);
        private.apply(Change::Private(true));
        let before = (dir.names(), dir.read("intro.dat"));
        assert_eq!(private.intro_menu(&film(), 0).retained, None, "D10 : la valeur écrite n'est pas montrée");
        assert_eq!(private.set_intro(&film(), 60, NOW + DAY), Some(false));
        assert_eq!(private.intro_menu(&film(), 0).retained, Some(60));
        assert_eq!(private.clear_intro(&film()), Some(false));
        assert_eq!(private.intro_menu(&film(), 0).retained, None);
        assert_eq!((dir.names(), dir.read("intro.dat")), before);
    }

    #[test]
    fn given_a_path_that_cannot_be_recorded_when_an_intro_is_set_then_nothing_is_retained() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert_eq!(data.set_intro(Path::new("sans-dossier.mp4"), 42, NOW), None);
    }

    #[test]
    fn given_an_intro_when_less_than_30_seconds_would_remain_then_the_file_is_opened_at_the_beginning() {
        assert_eq!(intro_target_us(42, 72 * SECOND), Some(42 * SECOND), "30 s restantes");
        assert_eq!(intro_target_us(42, 72 * SECOND - 1), None);
        assert_eq!(intro_target_us(42, 60 * SECOND), None, "D7");
        assert_eq!(intro_target_us(42, 0), None);
        assert_eq!(intro_target_us(42, -1), None);
    }

    #[test]
    fn given_a_retained_intro_when_the_app_restarts_then_it_applies_to_its_folder_only() {
        let dir = TempDir::new();
        assert!(set_intro(&mut dir.data(NOW), 42, NOW), "écrit");
        let data = dir.data(NOW + DAY);
        assert_eq!(data.intro_start(&video("autre.mp4")), Some(42));
        assert_eq!(data.intro_start(&video("sous-dossier").join("autre.mp4")), None, "D13");
    }

    #[test]
    fn given_private_mode_or_an_excluded_folder_when_an_intro_is_retained_then_only_the_session_sees_it() {
        let dir = TempDir::new();
        assert!(set_intro(&mut dir.data(NOW), 42, NOW));
        let mut private = dir.data(NOW);
        private.apply(Change::Private(true));
        assert_eq!(private.intro_start(&film()), None, "la valeur écrite n'est pas appliquée");
        let before = (dir.names(), dir.read("intro.dat"));
        assert!(!set_intro(&mut private, 60, NOW + DAY));
        private.note_intro_used(&film(), NOW + 3 * DAY);
        assert_eq!(private.intro_start(&film()), Some(60));
        assert_eq!((dir.names(), dir.read("intro.dat")), before, "D10 : rien d'écrit");
    }

    #[test]
    fn given_an_applied_intro_when_it_is_noted_then_its_last_use_is_refreshed() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        set_intro(&mut data, 42, NOW);
        let before = dir.read("intro.dat");
        data.note_intro_used(&film(), NOW + 2 * DAY);
        assert_ne!(dir.read("intro.dat"), before);
        assert!(!contains(&dir.read("intro.dat"), MARKER) && !contains(&dir.read("intro.dat"), "Videos"));
    }

    /// Ouvre le film à 0:42 par le début du dossier, passe par `positions`, le quitte à la dernière et rend la reprise.
    fn resume_after_intro_open(positions: &[i64]) -> Option<u32> {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let mut floor = IntroFloor::opened_at(42 * SECOND, true);
        for &position in positions {
            floor.moved(position);
        }
        let last = *positions.last().expect("position");
        data.on_leave_from(&film(), last, DURATION, false, floor, NOW);
        data.saved_position(&film())
    }

    #[test]
    fn given_a_file_opened_after_the_intro_when_it_is_left_within_5_seconds_then_no_resume_is_written() {
        assert_eq!(resume_after_intro_open(&[42 * SECOND]), None);
        assert_eq!(resume_after_intro_open(&[42 * SECOND, 44 * SECOND]), None);
        assert_eq!(resume_after_intro_open(&[47 * SECOND - 1]), None);
        assert_eq!(resume_after_intro_open(&[47 * SECOND]), Some(47));
        assert_eq!(resume_after_intro_open(&[42 * SECOND, 50 * SECOND]), Some(50));
    }

    #[test]
    fn given_a_return_before_the_intro_when_the_file_is_left_then_the_ordinary_rule_applies() {
        assert_eq!(resume_after_intro_open(&[42 * SECOND, 0, 20 * SECOND]), Some(20));
        assert_eq!(resume_after_intro_open(&[42 * SECOND, 0, 44 * SECOND]), Some(44), "regardé depuis le début");
        assert_eq!(resume_after_intro_open(&[42 * SECOND, 0, 2 * SECOND]), None);
    }

    #[test]
    fn given_a_file_not_opened_by_the_intro_when_left_then_the_minimum_counts_from_zero() {
        assert_eq!(IntroFloor::opened_at(42 * SECOND, false), IntroFloor::default(), "reprise");
    }

    /// Un dossier à la place de `name` : l'écriture atomique de ce fichier échoue.
    fn block_writes(dir: &TempDir, name: &str) {
        if dir.0.join(name).is_file() {
            fs::remove_file(dir.0.join(name)).expect("retrait");
        }
        fs::create_dir_all(dir.0.join(name).join("occupe")).expect("dossier");
    }

    #[test]
    fn given_a_key_that_cannot_be_written_when_an_intro_is_set_then_nothing_is_announced() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        block_writes(&dir, "resume.key");
        assert_eq!(data.set_intro(&film(), 42, NOW), None);
        assert_eq!(data.intro_start(&film()), None);
    }

    #[test]
    fn given_an_intro_file_that_cannot_be_written_when_an_intro_is_set_then_it_holds_for_the_session() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        block_writes(&dir, "intro.dat");
        assert_eq!(data.set_intro(&film(), 42, NOW), Some(false));
        assert_eq!(data.intro_start(&film()), Some(42));
    }

    #[test]
    fn given_an_intro_file_that_cannot_be_written_when_the_intro_is_forgotten_then_it_says_session_only() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        set_intro(&mut data, 42, NOW);
        block_writes(&dir, "intro.dat");
        assert_eq!(data.clear_intro(&film()), Some(false));
        assert_eq!(data.intro_start(&film()), None);
    }

    #[test]
    fn given_the_end_of_the_stream_when_the_file_is_left_then_its_position_is_forgotten() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW);
        assert_eq!(data.on_started(&film(), DURATION, NOW), Some(120 * SECOND));
        data.on_leave(&film(), DURATION, DURATION, true, NOW + 10);
        assert_eq!(data.on_started(&film(), DURATION, NOW + 20), None, "relu jusqu'au bout : on repart du début");
    }

    #[test]
    fn given_resume_off_when_a_file_is_played_then_no_resume_file_or_key_is_created_but_recents_still_work() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Resume(false));
        let _ = data.on_started(&film(), DURATION, NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        assert_eq!(dir.names(), ["preferences.toml", "recent.dat"]);
        assert_eq!(data.on_started(&film(), DURATION, NOW + 90), None);
    }

    #[test]
    fn given_recents_off_when_a_file_is_played_then_no_recent_file_exists_and_the_list_says_it_is_disabled() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Recents(false));
        let _ = data.on_started(&film(), DURATION, NOW);
        assert_eq!(dir.names(), ["preferences.toml"]);
        assert!(!data.recents_enabled() && data.recents().is_empty());
    }

    #[test]
    fn given_recents_turned_off_when_the_list_was_full_then_the_file_is_erased_at_once() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let _ = data.on_started(&film(), DURATION, NOW);
        assert!(dir.names().contains(&"recent.dat".to_owned()));
        data.apply(Change::Recents(false));
        assert!(!dir.names().contains(&"recent.dat".to_owned()));
    }

    #[test]
    fn given_old_entries_when_the_player_starts_then_resume_older_than_365_days_is_not_offered() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW);
        let mut later = dir.data(NOW + 366 * DAY);
        assert_eq!(later.on_started(&film(), DURATION, NOW + 366 * DAY), None, "C28 : purgée au démarrage");
    }

    #[test]
    fn given_twelve_files_when_opened_then_ten_recents_are_kept_most_recent_first() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        for n in 0..12u64 {
            let _ = data.on_started(&video(&format!("ZZ-TEST-{n:02}.mp4")), DURATION, NOW + n);
        }
        let names: Vec<String> = data.recents().into_iter().map(|r| r.name).collect();
        assert_eq!(names.len(), 10);
        assert_eq!(names[0], "ZZ-TEST-11.mp4");
        assert_eq!(names[9], "ZZ-TEST-02.mp4");
    }

    #[test]
    fn given_an_unrecordable_path_when_the_file_starts_then_playback_goes_on_and_nothing_is_written() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let long = PathBuf::from(format!(r"C:\{}.mp4", "a".repeat(2000)));
        assert_eq!(data.on_started(&long, DURATION, NOW), None);
        assert!(data.recents().is_empty());
        assert!(!dir.names().contains(&"recent.dat".to_owned()));
    }

    // --- Effacement ---

    #[test]
    fn given_the_clear_buttons_when_pressed_then_the_list_the_resume_entries_and_the_key_are_gone() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        let _ = data.on_started(&film(), DURATION, NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        assert!(data.clear_recents());
        assert_eq!(dir.names(), ["resume.dat", "resume.key"], "la liste seule est effacée");
        assert!(data.erase_history());
        assert!(!dir.names().iter().any(|n| n.starts_with("resume") || n == "recent.dat"), "{:?}", dir.names());
        assert!(data.recents().is_empty());
        assert_eq!(data.on_started(&film(), DURATION, NOW + 90), None);
    }

    // --- Préférences refusées (C32, C43) et réinitialisation (C33) ---

    #[test]
    fn given_a_hostile_preferences_file_when_the_player_starts_then_defaults_apply_nothing_is_recorded_and_the_file_stays()
     {
        let hostile: [(&[u8], i32); 5] = [
            (b"version = 1\ntheme = \"neon\"\n", 10),
            (b"version = 1\nsurprise = 3\n", 9),
            (b"theme = \"dark\"\n", 6),
            (b"version = 99\n", 8),
            (b"version = 1\ntheme = \"da", 4),
        ];
        for (bytes, code) in hostile {
            let dir = TempDir::new();
            dir.put("preferences.toml", bytes);
            let mut data = dir.data(NOW);
            assert_eq!(fault_code(data.fault()), code, "{bytes:?}");
            assert_eq!(data.preferences(), Preferences::default());
            let _ = data.on_started(&film(), DURATION, NOW);
            data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
            assert_eq!(data.apply(Change::Theme(Theme::Light)), Saved::NotSaved(NotSaved::FaultyFile));
            assert_eq!(dir.read("preferences.toml"), bytes, "le fichier fautif n'est pas écrasé");
            assert_eq!(dir.names(), ["preferences.toml", "utsushi.log"], "rien n'est enregistré avant la décision");
            assert!(!contains(&dir.read("utsushi.log"), MARKER), "C29 : le journal ne porte aucun chemin");
        }
    }

    /// S12 : un fichier d'une version plus récente ou illisible ne bloque pas le démarrage, est signalé, et un choix de
    /// sous-titres ne l'écrase pas.
    #[test]
    fn given_a_newer_or_unreadable_preferences_file_when_a_subtitle_choice_is_remembered_then_the_file_stays() {
        for file in [&b"version = 5\nsubtitle_shown = true\n"[..], b"ZZ-TEST illisible", b"\xff\xfe\x00"] {
            let dir = TempDir::new();
            dir.put("preferences.toml", file);
            let mut data = dir.data(NOW);
            assert!(data.fault().is_some(), "signalé : {file:?}");
            assert_eq!(data.preferences(), Preferences::default());
            data.remember_subtitles(french_full(), false);
            data.remember_subtitles(SubtitlePick::Off, false);
            drop(data);
            assert_eq!(dir.read("preferences.toml"), file, "le fichier n'est pas écrasé");
        }
    }

    #[test]
    fn given_a_too_big_preferences_file_when_the_player_starts_then_it_is_refused_with_the_matching_code() {
        let dir = TempDir::new();
        dir.put("preferences.toml", &vec![b'#'; 17 * 1024]);
        assert_eq!(fault_code(dir.data(NOW).fault()), 1);
    }

    #[test]
    fn given_the_faulty_file_when_the_user_decides_to_replace_it_then_it_is_written_and_recording_resumes() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"version = 99\n");
        let mut data = dir.data(NOW);
        assert_eq!(data.replace_faulty_file(NOW), Saved::Written);
        assert_eq!(fault_code(data.fault()), 0);
        assert!(contains(&dir.read("preferences.toml"), "version = 4"));
        let _ = data.on_started(&film(), DURATION, NOW);
        assert!(dir.names().contains(&"recent.dat".to_owned()));
    }

    #[test]
    fn given_a_faulty_file_when_the_message_is_closed_without_deciding_then_the_file_is_still_not_overwritten() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"n'importe quoi");
        let mut data = dir.data(NOW);
        let _ = data.acknowledge_first_use();
        assert_eq!(dir.read("preferences.toml"), b"n'importe quoi");
        assert!(data.fault().is_some(), "la décision reste à prendre");
    }

    #[test]
    fn given_the_reset_when_confirmed_then_the_file_is_deleted_and_the_defaults_return_without_restart() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Theme(Theme::Light));
        data.apply(Change::Color(ColorChoice::Bt601));
        assert!(dir.names().contains(&"preferences.toml".to_owned()));
        assert!(data.reset(NOW));
        assert_eq!(data.preferences(), Preferences::default());
        assert!(!dir.names().contains(&"preferences.toml".to_owned()));
        assert!(data.first_use_pending());
    }

    #[test]
    fn given_a_faulty_file_when_reset_then_the_file_is_deleted_and_the_fault_is_gone() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"version = 99\n");
        let mut data = dir.data(NOW);
        assert!(data.reset(NOW));
        assert_eq!(fault_code(data.fault()), 0);
        assert_eq!(dir.names(), ["utsushi.log"], "seul le journal du refus reste (sans chemin)");
    }

    // --- C29 : aucun chemin dans les messages ---

    #[test]
    fn given_every_code_when_listed_then_the_codes_are_distinct_and_no_text_carries_a_path() {
        use std::collections::HashSet;
        let faults = [
            PrefsFault::TooLarge,
            PrefsFault::Unreadable,
            PrefsFault::NotText,
            PrefsFault::Malformed,
            PrefsFault::DuplicateKey,
            PrefsFault::VersionMissing,
            PrefsFault::VersionInvalid,
            PrefsFault::VersionOther,
            PrefsFault::UnknownKey,
            PrefsFault::OutOfRange,
        ];
        let codes: HashSet<i32> = faults.iter().map(|f| fault_code(Some(*f))).collect();
        assert_eq!(codes.len(), faults.len());
        assert!(codes.iter().all(|c| (1..=10).contains(c)));
        let notes = [
            PanelNote::None,
            PanelNote::PrivateNotKept,
            PanelNote::FaultyFileKept,
            PanelNote::SaveFailed,
            PanelNote::Erased,
            PanelNote::Reset,
        ];
        assert_eq!(notes.iter().map(|n| n.code()).collect::<HashSet<_>>().len(), notes.len());
        // Les messages venus du stockage restent des textes fixes, sans chemin.
        for error in [StoreError::NotRecordable, StoreError::OutOfRange, StoreError::NoDataDir] {
            assert!(!error.to_string().contains(MARKER));
        }
    }

    // --- Effacer l'historique (RGPD) ---

    #[test]
    fn given_a_full_history_when_it_is_erased_then_the_list_the_resume_entries_and_the_key_are_gone_but_not_the_settings()
     {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.apply(Change::Theme(Theme::Light));
        let _ = data.on_started(&film(), DURATION, NOW);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        assert!(dir.names().contains(&"resume.key".to_owned()));
        assert!(data.erase_history());
        assert_eq!(dir.names(), ["preferences.toml"], "tout l'historique, la clé comprise, et rien d'autre");
        assert!(data.recents().is_empty());
        assert_eq!(data.on_started(&film(), DURATION, NOW + 90), None, "plus de reprise");
        assert_eq!(data.preferences().theme, Theme::Light, "les réglages restent");
    }

    #[test]
    fn given_an_empty_history_when_it_is_erased_then_nothing_fails_and_no_file_is_created() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        assert!(data.erase_history());
        assert!(dir.names().is_empty());
    }

    // --- Dossier de données introuvable : mode privé pour la session ---

    #[test]
    fn given_no_data_folder_when_the_player_starts_then_it_runs_in_private_mode_and_says_so() {
        let mut data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
        assert!(data.storage_unavailable() && data.is_private());
        assert!(data.preferences().private_mode);
        assert!(!data.first_use_pending(), "rien ne pourrait être acquitté");
        assert_eq!(fault_code(data.fault()), 0);
        assert!(!data.recents_enabled() && data.recents().is_empty());
        let dir = TempDir::new();
        let usable = Data::from_dir(Ok(dir.0.clone()), NOW);
        assert!(!usable.storage_unavailable());
        // Un fichier lu et fermé : rien n'est écrit, rien n'est repris, la lecture n'est pas gênée.
        assert_eq!(data.on_started(&film(), DURATION, NOW), None);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        assert_eq!(data.on_started(&film(), DURATION, NOW + 90), None);
        assert!(data.recents().is_empty());
    }

    #[test]
    fn given_no_data_folder_when_settings_change_then_they_apply_to_the_session_only_and_the_private_mode_stays() {
        let mut data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
        assert_eq!(data.apply(Change::Theme(Theme::Light)), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(data.preferences().theme, Theme::Light);
        assert_eq!(data.apply(Change::Private(false)), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(
            data.is_private(),
            "sans dossier, quitter le mode privé ferait croire que quelque chose est enregistré"
        );
        assert_eq!(data.acknowledge_first_use(), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(data.replace_faulty_file(NOW), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(data.reset(NOW) && data.erase_history() && data.clear_recents());
        assert_eq!(data.preferences().theme, Theme::Dark, "la réinitialisation revient aux défauts, en mode privé");
        assert!(data.is_private());
    }

    #[test]
    fn given_the_unavailable_storage_when_its_state_is_shown_then_nothing_carries_a_path() {
        let data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
        let shown = format!("{:?}", data.preferences());
        assert!(!shown.contains('\\') && !shown.contains("Users"), "{shown}");
        assert!(!StoreError::NoDataDir.to_string().contains('\\'));
    }

    #[test]
    fn given_a_failing_store_when_a_setting_changes_then_it_is_applied_to_the_session_and_reported_as_failed() {
        // Le « dossier » de données est un fichier : toute écriture échoue.
        let dir = TempDir::new();
        dir.put("occupe", b"x");
        let mut data = Data::new(Store::open(dir.0.join("occupe"), NOW));
        assert_eq!(data.apply(Change::Theme(Theme::Light)), Saved::Failed);
        assert_eq!(data.preferences().theme, Theme::Light);
        assert_eq!(PanelNote::from(Saved::Failed), PanelNote::SaveFailed);
    }

    // --- Dossiers exclus (sous-lot 2.7, C92 à C96, C102) ---

    /// Un dossier réel sous le dossier de données du test (il disparaît avec lui) et un fichier de synthèse dedans.
    fn excluded_folder(dir: &TempDir) -> (PathBuf, PathBuf) {
        let folder = dir.0.parent().expect("racine").join(format!("{MARKER}-dossier"));
        fs::create_dir_all(&folder).expect("dossier");
        let file = folder.join(format!("{MARKER}.mp4"));
        fs::write(&file, b"x").expect("fichier");
        (folder, file)
    }

    /// Un fichier réel hors de tout dossier exclu : un chemin que le système ne résout pas serait exclu par défaut.
    fn outside_file(dir: &TempDir) -> PathBuf {
        let file = dir.0.parent().expect("racine").join(format!("{MARKER}-hors.mp4"));
        fs::create_dir_all(file.parent().expect("racine")).expect("dossier");
        fs::write(&file, b"x").expect("fichier");
        file
    }

    #[test]
    fn given_an_excluded_folder_when_its_file_is_played_and_left_then_the_data_folder_does_not_change() {
        let dir = TempDir::new();
        let (folder, file) = excluded_folder(&dir);
        let mut data = dir.data(NOW);
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::Added);
        let before: Vec<_> = dir.names().into_iter().map(|n| (n.clone(), dir.read(&n))).collect();
        assert_eq!(data.on_started(&file, DURATION, NOW), None, "pas de reprise proposée");
        data.on_leave(&file, 120 * SECOND, DURATION, false, NOW + 60);
        data.on_leave(&file, 0, DURATION, true, NOW + 90);
        assert!(data.recents().is_empty());
        let after: Vec<_> = dir.names().into_iter().map(|n| (n.clone(), dir.read(&n))).collect();
        assert_eq!(before, after, "C92 : ni créé ni modifié");
        // Un fichier hors du dossier est enregistré comme avant.
        let _ = data.on_started(&outside_file(&dir), DURATION, NOW);
        assert_eq!(data.recents().len(), 1);
    }

    #[test]
    fn given_folders_and_errors_when_added_then_each_gets_its_own_note_and_the_list_stays_valid() {
        let dir = TempDir::new();
        let (folder, file) = excluded_folder(&dir);
        let mut data = dir.data(NOW);
        let _ = data.on_started(&file, DURATION, NOW);
        assert_eq!(data.recents().len(), 1);
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::AddedRecentsRemoved, "C95 : récents retirés");
        assert!(data.recents().is_empty());
        assert_eq!(data.exclusions().len(), 1);
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::Added, "déjà là : rien de plus");
        assert_eq!(data.add_exclusion(Path::new(r"DEMO\Prive")), ExclusionNote::Relative);
        assert_eq!(data.add_exclusion(&folder.join("absent")), ExclusionNote::NotAFolder);
        assert_eq!(data.add_exclusion(&file), ExclusionNote::NotAFolder, "un fichier n'est pas un dossier");
        assert_eq!(data.add_exclusion(Path::new(&format!(r"C:\{}", "a".repeat(1100)))), ExclusionNote::TooLong);
        assert_eq!(data.add_exclusion(Path::new("")), ExclusionNote::Invalid);
        assert_eq!(data.exclusions().len(), 1, "la liste est restée valide");
        assert_eq!(data.remove_exclusion(7), ExclusionNote::NotAFolder);
        assert_eq!(data.remove_exclusion(0), ExclusionNote::Removed);
        assert!(data.exclusions().is_empty() && !dir.names().contains(&"exclusions.dat".to_owned()));
    }

    #[test]
    fn given_the_exclusion_notes_when_coded_then_each_code_is_distinct_and_within_the_translated_range() {
        let notes = [
            ExclusionNote::None,
            ExclusionNote::Added,
            ExclusionNote::AddedRecentsRemoved,
            ExclusionNote::Relative,
            ExclusionNote::NotAFolder,
            ExclusionNote::TooLong,
            ExclusionNote::Invalid,
            ExclusionNote::Full,
            ExclusionNote::ListUnreadable,
            ExclusionNote::SaveFailed,
            ExclusionNote::PrivateNotKept,
            ExclusionNote::Removed,
        ];
        let codes: Vec<i32> = notes.iter().map(|n| n.code()).collect();
        assert_eq!(codes, (0..=11).collect::<Vec<_>>(), "les textes de `Texts.excluded-note` vont de 1 à 11");
    }

    #[test]
    fn given_an_unreadable_exclusion_file_when_used_then_nothing_is_recorded_and_the_file_is_never_overwritten() {
        let dir = TempDir::new();
        let (folder, file) = excluded_folder(&dir);
        dir.put("exclusions.dat", b"corrompu");
        let mut data = dir.data(NOW);
        assert!(data.exclusions_unreadable());
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::ListUnreadable);
        assert_eq!(data.remove_exclusion(0), ExclusionNote::ListUnreadable);
        assert_eq!(data.on_started(&film(), DURATION, NOW), None);
        data.on_leave(&film(), 120 * SECOND, DURATION, false, NOW + 60);
        let _ = data.on_started(&file, DURATION, NOW);
        assert!(data.recents().is_empty());
        assert_eq!(dir.names(), ["exclusions.dat"], "aucun autre fichier");
        assert_eq!(dir.read("exclusions.dat"), b"corrompu");
        // Réparé, puis « Réessayer » : tout reprend.
        dir.put(
            "exclusions.dat",
            b"utsushi-exclusions 1
",
        );
        data.reload_exclusions();
        assert!(!data.exclusions_unreadable());
        let _ = data.on_started(&film(), DURATION, NOW);
        assert_eq!(data.recents().len(), 1);
    }

    #[test]
    fn given_the_private_mode_when_a_folder_is_added_then_it_is_excluded_for_the_session_but_not_written() {
        let dir = TempDir::new();
        let (folder, file) = excluded_folder(&dir);
        let mut data = dir.data(NOW);
        data.apply(Change::Private(true));
        assert_eq!(data.add_exclusion(&folder), ExclusionNote::PrivateNotKept);
        assert_eq!(data.exclusions().len(), 1);
        assert!(dir.names().is_empty(), "le mode privé n'écrit rien : {:?}", dir.names());
        assert_eq!(data.on_started(&file, DURATION, NOW), None);
    }

    #[test]
    fn given_private_mode_when_a_sound_setting_changes_then_it_applies_to_session_and_nothing_is_written() {
        let dir = TempDir::new();
        let original = b"version = 4\nprivate_mode = true\ntheme = \"light\"\n";
        dir.put("preferences.toml", original);
        let mut data = dir.data(NOW);

        assert_eq!(data.apply(Change::AudioClearVoices(true)), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(data.preferences().audio_clear_voices);
        assert_eq!(dir.read("preferences.toml"), original);

        assert_eq!(data.apply(Change::AudioClearVoicesDb(9)), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(data.preferences().audio_clear_voices_db, 9);
        assert_eq!(dir.read("preferences.toml"), original);

        assert_eq!(data.apply(Change::AudioNightMode(true)), Saved::NotSaved(NotSaved::PrivateMode));
        assert!(data.preferences().audio_night_mode);
        assert_eq!(dir.read("preferences.toml"), original);

        assert_eq!(
            data.apply(Change::AudioNightStrength(NightStrength::Strong)),
            Saved::NotSaved(NotSaved::PrivateMode)
        );
        assert_eq!(data.preferences().audio_night_strength, NightStrength::Strong);
        assert_eq!(dir.read("preferences.toml"), original);

        assert_eq!(data.apply(Change::AudioDelayStep(100)), Saved::NotSaved(NotSaved::PrivateMode));
        assert_eq!(data.preferences().audio_delay_step_ms, 100);
        assert_eq!(dir.read("preferences.toml"), original);
    }

    #[test]
    fn given_private_mode_when_the_equalizer_changes_then_the_sound_changes_and_nothing_is_written() {
        let dir = TempDir::new();
        let original = b"version = 4\nprivate_mode = true\ntheme = \"light\"\n";
        dir.put("preferences.toml", original);
        let mut data = dir.data(NOW);

        assert_eq!(data.apply(Change::AudioEqualizer(EqualizerSetting::Bass)), Saved::NotSaved(NotSaved::PrivateMode));
        let processing = crate::audio::AudioProcessing::from_prefs(&data.preferences());
        assert_eq!(processing.equalizer_db, [5, 3, 0, 0, 0]);
        assert_eq!(dir.read("preferences.toml"), original);
    }

    #[test]
    fn given_an_equalizer_changed_in_private_mode_when_leaving_it_then_the_setting_is_saved_like_the_others() {
        let dir = TempDir::new();
        dir.put("preferences.toml", b"version = 4\nprivate_mode = true\n");
        let mut data = dir.data(NOW);
        data.apply(Change::AudioEqualizer(EqualizerSetting::Bass));

        assert_eq!(data.apply(Change::Private(false)), Saved::Written);
        drop(data);
        assert_eq!(dir.data(NOW + DAY).preferences().audio_equalizer, EqualizerSetting::Bass);
    }

    #[test]
    fn given_bands_moved_in_a_row_when_previewed_then_the_sound_follows_and_the_file_is_written_only_on_save() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let before = dir.read("preferences.toml");

        data.preview_equalizer(EqualizerSetting::Custom([1, 0, 0, 0, 0]));
        data.preview_equalizer(EqualizerSetting::Custom([2, 0, 0, 0, 40]));
        assert_eq!(data.preferences().audio_equalizer, EqualizerSetting::Custom([2, 0, 0, 0, 12]));
        assert_eq!(dir.read("preferences.toml"), before);

        assert_eq!(data.save_equalizer(), Some(Saved::Written));
        assert_eq!(data.save_equalizer(), None);
        drop(data);
        assert_eq!(dir.data(NOW + DAY).preferences().audio_equalizer, EqualizerSetting::Custom([2, 0, 0, 0, 12]));
    }

    #[test]
    fn given_an_equalizer_waiting_to_be_saved_when_the_settings_are_reset_then_it_is_dropped() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        data.preview_equalizer(EqualizerSetting::Bass);

        assert!(data.reset(NOW));
        assert_eq!(data.preferences().audio_equalizer, EqualizerSetting::Flat);
        assert_eq!(data.save_equalizer(), None);
    }

    #[test]
    fn given_private_mode_when_a_previewed_equalizer_is_saved_then_nothing_is_written() {
        let dir = TempDir::new();
        let original = b"version = 4\nprivate_mode = true\n";
        dir.put("preferences.toml", original);
        let mut data = dir.data(NOW);
        data.preview_equalizer(EqualizerSetting::Bass);

        assert_eq!(data.save_equalizer(), Some(Saved::NotSaved(NotSaved::PrivateMode)));
        assert_eq!(data.preferences().audio_equalizer, EqualizerSetting::Bass);
        assert_eq!(dir.read("preferences.toml"), original);
    }

    #[test]
    fn given_an_equalizer_setting_when_reopened_then_identical_and_flat_leaves_no_key() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        let custom = EqualizerSetting::Custom([1, -2, 0, 12, -12]);
        assert_eq!(data.apply(Change::AudioEqualizer(EqualizerSetting::Custom([1, -2, 0, 40, -40]))), Saved::Written);
        assert_eq!(data.preferences().audio_equalizer, custom);
        drop(data);

        let mut data = dir.data(NOW + DAY);
        assert_eq!(data.preferences().audio_equalizer, custom);
        data.apply(Change::AudioEqualizer(EqualizerSetting::Custom([0; 5])));
        let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
        assert!(!text.contains("audio_eq"), "{text}");
    }

    #[test]
    fn given_sound_settings_changed_when_reopened_then_values_are_identical() {
        let dir = TempDir::new();
        let mut data = dir.data(NOW);
        data.acknowledge_first_use();
        assert_eq!(data.apply(Change::AudioClearVoices(true)), Saved::Written);
        assert_eq!(data.apply(Change::AudioClearVoicesDb(9)), Saved::Written);
        assert_eq!(data.apply(Change::AudioNightMode(true)), Saved::Written);
        assert_eq!(data.apply(Change::AudioNightStrength(NightStrength::Strong)), Saved::Written);
        assert_eq!(data.apply(Change::AudioDelayStep(100)), Saved::Written);
        let text = String::from_utf8(dir.read("preferences.toml")).expect("texte");
        assert!(text.contains("\nversion = 4\n"), "{text}");
        assert!(text.contains("audio_clear_voices = true\n"), "{text}");
        assert!(text.contains("audio_clear_voices_db = 9\n"), "{text}");
        assert!(text.contains("audio_night_mode = true\n"), "{text}");
        assert!(text.contains("audio_night_strength = \"strong\"\n"), "{text}");
        assert!(text.contains("audio_delay_step_ms = 100\n"), "{text}");
        assert!(!text.contains("audio_delay_ms"), "le décalage lui-même n'est jamais écrit");
        drop(data);

        let reopened = dir.data(NOW + DAY);
        let p = reopened.preferences();
        assert_eq!(
            (
                p.audio_clear_voices,
                p.audio_clear_voices_db,
                p.audio_night_mode,
                p.audio_night_strength,
                p.audio_delay_step_ms,
            ),
            (true, 9, true, NightStrength::Strong, 100)
        );
    }

    #[test]
    fn from_panel_audio_valide_les_bornes_et_rejette_hors_liste() {
        // Valeurs acceptées.
        assert_eq!(Change::from_panel("audio-clear-voices", 0), Some(Change::AudioClearVoices(false)));
        assert_eq!(Change::from_panel("audio-clear-voices", 1), Some(Change::AudioClearVoices(true)));
        for db in 1..=9 {
            assert_eq!(
                Change::from_panel("audio-clear-voices-db", i32::from(db)),
                Some(Change::AudioClearVoicesDb(db))
            );
        }
        assert_eq!(Change::from_panel("audio-night-mode", 0), Some(Change::AudioNightMode(false)));
        assert_eq!(Change::from_panel("audio-night-mode", 1), Some(Change::AudioNightMode(true)));
        assert_eq!(
            Change::from_panel("audio-night-strength", 0),
            Some(Change::AudioNightStrength(NightStrength::Light))
        );
        assert_eq!(
            Change::from_panel("audio-night-strength", 1),
            Some(Change::AudioNightStrength(NightStrength::Medium))
        );
        assert_eq!(
            Change::from_panel("audio-night-strength", 2),
            Some(Change::AudioNightStrength(NightStrength::Strong))
        );
        for step in [10u16, 25, 50, 100] {
            assert_eq!(Change::from_panel("audio-delay-step", i32::from(step)), Some(Change::AudioDelayStep(step)));
        }

        // Valeurs hors liste / hors bornes rejetées à l'entrée (n'atteignent ni le moteur ni le fichier).
        for bad in [-1, 2, 99, i32::MIN, i32::MAX] {
            assert_eq!(Change::from_panel("audio-clear-voices", bad), None);
            assert_eq!(Change::from_panel("audio-night-mode", bad), None);
        }
        for bad in [-5, 0, 10, 40, 256, i32::MAX] {
            assert_eq!(Change::from_panel("audio-clear-voices-db", bad), None);
        }
        for bad in [-1, 3, 4, 99] {
            assert_eq!(Change::from_panel("audio-night-strength", bad), None);
        }
        for bad in [-50, 0, 1, 15, 30, 75, 150, 200, 5000] {
            assert_eq!(Change::from_panel("audio-delay-step", bad), None);
        }
    }

    #[test]
    fn given_no_data_folder_when_a_folder_is_added_then_nothing_is_kept_and_it_says_so() {
        let mut data = Data::from_dir(Err(StoreError::NoDataDir), NOW);
        assert_eq!(data.add_exclusion(Path::new(r"C:\Windows")), ExclusionNote::PrivateNotKept);
        assert_eq!(data.remove_exclusion(0), ExclusionNote::PrivateNotKept);
        assert!(data.exclusions().is_empty() && !data.exclusions_unreadable() && data.data_dir().is_none());
        assert!(data.clear_resume());
    }

    #[test]
    fn given_a_resume_when_it_is_erased_then_positions_and_key_go_but_the_exclusion_list_stays() {
        let dir = TempDir::new();
        let (folder, _) = excluded_folder(&dir);
        let mut data = dir.data(NOW);
        data.add_exclusion(&folder);
        let _ = data.on_started(&outside_file(&dir), DURATION, NOW);
        data.on_leave(&outside_file(&dir), 120 * SECOND, DURATION, false, NOW + 60);
        assert!(dir.names().contains(&"resume.dat".to_owned()));
        assert!(data.clear_resume());
        assert!(!dir.names().contains(&"resume.dat".to_owned()) && !dir.names().contains(&"resume.key".to_owned()));
        assert_eq!(data.exclusions().len(), 1);
        assert_eq!(data.data_dir().as_deref(), Some(dir.0.as_path()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn un_second_lecteur_n_annonce_pas_un_effacement_qu_il_ne_fait_pas() {
        let mut second = Data::unavailable().for_this_session();
        assert!(second.is_private() && second.storage_unavailable());
        assert!(!second.erase_history() && !second.clear_recents() && !second.clear_resume() && !second.reset(NOW));
        let mut without_folder = Data::unavailable();
        assert!(without_folder.erase_history() && without_folder.reset(NOW), "rien à effacer");
    }
}
