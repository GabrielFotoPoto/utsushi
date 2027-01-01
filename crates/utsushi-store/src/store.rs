//! Le stockage local : préférences, clé locale, reprise de lecture et fichiers récents.
//!
//! Toutes les opérations prennent l'heure en paramètre (secondes Unix) : aucune horloge cachée, tests exacts.
//! Rien n'est écrit en mode privé, ni quand l'option correspondante est désactivée, ni tant qu'un fichier de
//! préférences refusé attend la décision de l'utilisateur (C26, C31, C32, C43).

use crate::error::StoreError;
use crate::exclusions::{self, ExclusionError, ExclusionFault, ExclusionList};
use crate::fsio::{self, Loaded};
use crate::identity::{ResumeId, identify, normalize};
use crate::intro::{self, IntroCache, IntroEntry};
use crate::journal::{Event, Journal};
use crate::prefs::{self, Preferences, PrefsFault, SCHEMA, Schema, WindowPlacement};
use crate::recent::{self, RecentEntry, RecentList};
use crate::resume::{self, ResumeCache, ResumeEntry};
use crate::system_crypto;
use std::path::{Path, PathBuf};

const PREFS_FILE: &str = "preferences.toml";
const RESUME_FILE: &str = "resume.dat";
const RECENT_FILE: &str = "recent.dat";
const KEY_FILE: &str = "resume.key";
const INTRO_FILE: &str = "intro.dat";
const EXCLUSIONS_FILE: &str = "exclusions.dat";
/// Noms de tous les fichiers de la crate : seuls ceux-là sont supprimés par l'effacement complet.
const OWNED_FILES: [&str; 6] = [PREFS_FILE, RESUME_FILE, RECENT_FILE, KEY_FILE, EXCLUSIONS_FILE, INTRO_FILE];
/// Le dernier usage d'un début n'est réécrit qu'après ce délai.
const INTRO_TOUCH_SECS: u64 = 24 * 3600;

/// Donnée de lecture jetée au démarrage parce qu'illisible ou hors bornes (le cache se reconstruit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    Resume,
    Recents,
    Key,
    Intro,
}

/// Pourquoi des réglages sont appliqués en mémoire sans être écrits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotWritten {
    /// Mode privé : rien n'est écrit pendant la session (C31).
    PrivateMode,
    /// Le fichier de préférences refusé attend la décision de l'utilisateur (C32, C43).
    FaultyFileKept,
}

/// Résultat d'un enregistrement de réglages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Written,
    NotWritten(NotWritten),
}

/// Le dossier d'un fichier ; `None` pour un chemin qui n'en nomme aucun.
fn folder_of(path: &Path) -> Option<&Path> {
    path.parent().filter(|folder| !folder.as_os_str().is_empty())
}

/// Le dossier de données de l'utilisateur : `%LOCALAPPDATA%\Utsushi\`, ou `~/Library/Application Support/Utsushi/`.
pub fn default_dir() -> Result<PathBuf, StoreError> {
    let base = data_root().ok_or(StoreError::NoDataDir)?;
    if !base.is_absolute() {
        return Err(StoreError::NoDataDir);
    }
    Ok(base.join("Utsushi"))
}

#[cfg(windows)]
fn data_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
fn data_root() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join("Library/Application Support"))
}

/// Ce que rend l'ajout d'un dossier à la liste d'exclusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedExclusion {
    /// `NotWritten(PrivateMode)` : le dossier est exclu pour la session mais la liste n'est pas écrite (C31).
    pub outcome: SaveOutcome,
    /// Fichiers récents retirés tout de suite parce qu'ils venaient de ce dossier (C95).
    pub recents_removed: usize,
}

pub struct Store {
    dir: PathBuf,
    schema: Schema<'static>,
    journal: Journal,
    clock: u64,
    prefs: Preferences,
    fault: Option<PrefsFault>,
    first_use: bool,
    key: Option<[u8; system_crypto::KEY_LEN]>,
    resume: ResumeCache,
    recents: RecentList,
    intros: IntroCache,
    /// Débuts retenus sans écriture (mode privé, dossier exclu, reprise coupée...) : dossier normalisé, secondes.
    session_intros: Vec<(String, u32)>,
    exclusions: ExclusionList,
    exclusions_fault: Option<ExclusionFault>,
    discarded: Vec<CacheKind>,
}

/// Debug sans la clé locale, sans les chemins des récents ni celui du dossier : seuls des états et des
/// compteurs, pour qu'un `{:?}` ou un `unwrap` qui échoue ne divulgue rien (C27, C29).
impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("preferences", &self.prefs)
            .field("prefs_fault", &self.fault)
            .field("first_use", &self.first_use)
            .field("has_key", &self.key.is_some())
            .field("resume_entries", &self.resume.len())
            .field("recent_entries", &self.recents.entries().len())
            .field("intro_entries", &self.intros.len())
            .field("session_intros", &self.session_intros.len())
            .field("excluded_folders", &self.exclusions.len())
            .field("exclusions_fault", &self.exclusions_fault)
            .field("discarded", &self.discarded)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Ouvre le stockage dans le dossier par défaut de l'utilisateur.
    pub fn open_default(now: u64) -> Result<Self, StoreError> {
        Ok(Self::open(default_dir()?, now))
    }

    /// Ouvre le stockage dans `dir` : lit les préférences (valeurs par défaut si elles sont absentes ou
    /// refusées), efface les données d'une fonction désactivée, charge la reprise et les récents, puis purge
    /// (C28). Ne crée ni dossier ni fichier si rien n'est à écrire. Ne renvoie jamais d'erreur : une donnée
    /// illisible est jetée et signalée par [`Store::prefs_fault`] ou [`Store::discarded`].
    pub fn open(dir: PathBuf, now: u64) -> Self {
        Self::open_with_schema(dir, now, SCHEMA)
    }

    /// Comme [`Store::open`] avec un autre schéma de préférences : sert à éprouver la migration de bout en bout
    /// avec une version fictive (le programme n'a qu'une version au lot 1).
    pub fn open_with_schema(dir: PathBuf, now: u64, schema: Schema<'static>) -> Self {
        let mut store = Self {
            schema,
            journal: Journal::new(&dir),
            dir,
            clock: now,
            prefs: Preferences::default(),
            fault: None,
            first_use: false,
            key: None,
            resume: ResumeCache::default(),
            recents: RecentList::default(),
            intros: IntroCache::default(),
            session_intros: Vec::new(),
            exclusions: ExclusionList::default(),
            exclusions_fault: None,
            discarded: Vec::new(),
        };
        store.load_preferences();
        store.load_exclusions();
        store.load_data();
        store
    }

    // ----- état -----

    /// Le dossier des données de la crate (celui d'Utsushi, jamais un fichier de l'utilisateur) : pour l'ouvrir.
    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub fn preferences(&self) -> &Preferences {
        &self.prefs
    }

    /// Le fichier de préférences refusé, s'il y en a un : les valeurs par défaut s'appliquent, le fichier n'est
    /// pas écrasé et rien n'est enregistré tant que l'utilisateur n'a pas décidé (C32, C43).
    pub fn prefs_fault(&self) -> Option<PrefsFault> {
        self.fault
    }

    /// Vrai tant que le message de première utilisation (C25) doit être montré : aucun fichier de préférences
    /// n'existe encore. Il s'efface par [`Store::acknowledge_first_use`].
    pub fn first_use_pending(&self) -> bool {
        self.first_use && self.fault.is_none()
    }

    pub fn is_private(&self) -> bool {
        self.prefs.private_mode && self.fault.is_none()
    }

    /// Données jetées à l'ouverture parce qu'illisibles (à signaler une fois à l'utilisateur).
    pub fn discarded(&self) -> &[CacheKind] {
        &self.discarded
    }

    /// Les fichiers récents à montrer : vide si la fonction est désactivée, en mode privé ou tant que les
    /// préférences sont refusées.
    pub fn recents(&self) -> &[RecentEntry] {
        if self.recents_active() { self.recents.entries() } else { &[] }
    }

    /// Rien n'est enregistré en mode privé, tant que les préférences sont refusées ni tant que la liste d'exclusion
    /// est illisible (C102) : jeter la liste ferait enregistrer des dossiers que l'utilisateur voulait exclure.
    fn recording_allowed(&self) -> bool {
        !self.is_private() && self.fault.is_none() && self.exclusions_fault.is_none()
    }

    fn resume_active(&self) -> bool {
        self.prefs.resume && self.recording_allowed()
    }

    fn recents_active(&self) -> bool {
        self.prefs.recents && self.recording_allowed()
    }

    // ----- préférences -----

    /// Applique ces réglages en mémoire et les écrit (atomiquement) sauf en mode privé ou tant qu'un fichier
    /// refusé attend la décision. Désactiver la reprise ou les récents efface ses données (même en mode privé :
    /// effacer n'écrit rien).
    pub fn set_preferences(&mut self, new: Preferences) -> Result<SaveOutcome, StoreError> {
        let old = std::mem::replace(&mut self.prefs, new);
        if old.recents && !self.prefs.recents {
            self.clear_recents()?;
        }
        if old.resume && !self.prefs.resume {
            self.clear_resume()?;
        }
        let audio_clear =
            if old.remember_audio && !self.prefs.remember_audio { self.clear_all_audio_tracks() } else { Ok(()) };
        if self.fault.is_some() {
            audio_clear?;
            return Ok(SaveOutcome::NotWritten(NotWritten::FaultyFileKept));
        }
        if self.prefs.private_mode {
            audio_clear?;
            return Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode));
        }
        self.write_preferences()?;
        self.first_use = false;
        audio_clear?;
        Ok(SaveOutcome::Written)
    }

    /// Retient ou efface le dossier de destination des captures d'image (issue #75).
    /// Applique en memoire dans tous les cas ; ecrit dans `preferences.toml` sauf en mode prive ou fichier refuse.
    pub fn set_capture_dir(&mut self, dir: Option<PathBuf>) -> Result<SaveOutcome, StoreError> {
        let mut next = self.prefs.clone();
        next.capture_dir = dir;
        self.set_preferences(next)
    }

    /// Retient la position et la taille de la fenêtre à sa fermeture (sous-lot 2.6, D18). Toujours appliquées en
    /// mémoire ; écrites (`Ok(true)`) seulement hors mode privé (C87), sans fichier refusé en attente, et une fois
    /// le message de première utilisation acquitté : fermer la fenêtre ne doit pas créer le fichier à la place de
    /// l'utilisateur (C25). Une valeur hors bornes n'est pas retenue.
    pub fn remember_window(&mut self, placement: WindowPlacement) -> Result<bool, StoreError> {
        if !placement.in_bounds() {
            return Ok(false);
        }
        let unchanged = self.prefs.window == Some(placement);
        self.prefs.window = Some(placement);
        if unchanged || !self.recording_allowed() || self.first_use {
            return Ok(false);
        }
        self.write_preferences()?;
        Ok(true)
    }

    /// Retient un réglage fait hors des préférences (choix de sous-titres). Appliqué en mémoire dans tous les cas ;
    /// écrit seulement si l'enregistrement est permis et le message de première utilisation acquitté (C25).
    pub fn remember_preferences(&mut self, new: Preferences) -> Result<bool, StoreError> {
        let unchanged = self.prefs == new;
        self.prefs = new;
        if unchanged || !self.recording_allowed() || self.first_use {
            return Ok(false);
        }
        self.write_preferences()?;
        Ok(true)
    }

    /// Retient le volume de sortie (0 à 100) pour la prochaine ouverture. Appliqué en mémoire dans tous les cas ;
    /// écrit seulement s'il a changé, si l'enregistrement est permis (ni mode privé, ni fichier refusé, ni liste
    /// d'exclusion illisible) et le message de première utilisation acquitté (C25). Une valeur hors bornes est ramenée
    /// dans 0 à 100.
    pub fn remember_volume(&mut self, volume: u8) -> Result<bool, StoreError> {
        let volume = volume.min(100);
        let unchanged = self.prefs.volume == volume;
        self.prefs.volume = volume;
        if unchanged || !self.recording_allowed() || self.first_use {
            return Ok(false);
        }
        self.write_preferences()?;
        Ok(true)
    }

    /// Acquitte le message de première utilisation : écrit le fichier de préférences (donc le message ne
    /// revient plus). En mode privé rien n'est écrit : le message reviendra à la session suivante.
    pub fn acknowledge_first_use(&mut self) -> Result<SaveOutcome, StoreError> {
        let current = self.prefs.clone();
        self.set_preferences(current)
    }

    /// Décision de l'utilisateur : remplacer le fichier refusé par les réglages en cours (valeurs par défaut
    /// ou réglages choisis depuis). Sans appel à cette méthode, le fichier refusé n'est jamais touché.
    pub fn replace_faulty_preferences(&mut self, now: u64) -> Result<SaveOutcome, StoreError> {
        self.clock = now;
        if self.prefs.private_mode {
            return Ok(SaveOutcome::NotWritten(NotWritten::PrivateMode));
        }
        self.write_preferences()?;
        self.fault = None;
        self.first_use = false;
        self.load_data();
        Ok(SaveOutcome::Written)
    }

    /// « Réinitialiser les réglages » (C33), après confirmation : supprime le fichier de préférences et revient
    /// aux valeurs par défaut sans redémarrage. Les données de reprise et de récents ne sont pas touchées ; les
    /// débuts retenus par dossier, qui sont des réglages, sont effacés.
    pub fn reset_preferences(&mut self, now: u64) -> Result<(), StoreError> {
        self.clock = now;
        fsio::remove_if_exists(&self.dir.join(PREFS_FILE))?;
        // Les préférences sont déjà supprimées : un échec ici ne doit pas laisser les anciens réglages en mémoire.
        let intros = self.clear_intros();
        self.prefs = Preferences::default();
        self.fault = None;
        self.first_use = true;
        self.load_data();
        intros
    }

    fn write_preferences(&mut self) -> Result<(), StoreError> {
        let text = prefs::render_with(&self.prefs, self.schema.current);
        self.write("preferences", PREFS_FILE, text.as_bytes())
    }

    fn load_preferences(&mut self) {
        let fault = match fsio::read_bounded(&self.dir.join(PREFS_FILE), prefs::MAX_FILE_BYTES) {
            Loaded::Absent => {
                self.first_use = true;
                return;
            }
            Loaded::Bytes(bytes) => match prefs::parse_with(&bytes, &self.schema) {
                Ok(parsed) => {
                    self.prefs = parsed;
                    return;
                }
                Err(fault) => fault,
            },
            Loaded::TooLarge => PrefsFault::TooLarge,
            Loaded::Unreadable => PrefsFault::Unreadable,
        };
        self.fault = Some(fault);
        self.journal.record(Event::PreferencesRefused(fault), self.clock);
    }

    // ----- reprise de lecture -----

    /// Position de reprise de ce fichier, en secondes. `None` si la reprise est désactivée, en mode privé,
    /// ou si le fichier n'a pas d'entrée (une entrée créée uniquement pour la piste audio porte `position_secs = 0`).
    pub fn resume_position(&self, path: &Path) -> Option<u32> {
        if !self.resume_active() || self.exclusions.excludes(path) {
            return None;
        }
        let id = identify(self.key.as_ref()?, path).ok()?;
        self.resume.get(&id).map(|e| e.position_secs).filter(|&secs| secs > 0)
    }

    /// Piste audio sans langue retenue pour ce fichier (`track_id > 0`). `None` si la mémorisation audio ou la
    /// reprise est désactivée, en mode privé, pour un dossier exclu ou sans entrée.
    pub fn resume_audio_track(&self, path: &Path) -> Option<u32> {
        if !self.prefs.remember_audio || !self.resume_active() || self.exclusions.excludes(path) {
            return None;
        }
        let id = identify(self.key.as_ref()?, path).ok()?;
        self.resume.get(&id).and_then(|e| e.audio_track_id)
    }

    /// Enregistre la position de ce fichier (à la fermeture), en conservant une éventuelle piste audio retenue.
    /// `Ok(false)` si rien n'a été écrit parce que la reprise est désactivée, que le mode privé est actif ou que les
    /// préférences attendent une décision : dans ce cas aucun fichier n'est créé ni modifié (C26).
    pub fn save_position(&mut self, path: &Path, position_secs: u32, now: u64) -> Result<bool, StoreError> {
        self.clock = now;
        if !self.resume_active() || self.exclusions.excludes(path) {
            return Ok(false);
        }
        if position_secs > resume::MAX_POSITION_SECS {
            return Err(StoreError::OutOfRange);
        }
        let key = self.ensure_key()?;
        let id = identify(&key, path).inspect_err(|_| self.journal.record(Event::CryptoFailed, now))?;
        let audio_track_id = self.resume.get(&id).and_then(|e| e.audio_track_id);
        self.resume.upsert(ResumeEntry { id, position_secs, saved_at: now, audio_track_id });
        self.persist_resume()?;
        Ok(true)
    }

    /// Enregistre la piste audio sans langue choisie pour ce fichier, à côté de sa position de reprise (`resume.dat`).
    /// `Ok(false)` en mode privé, si la mémorisation audio ou la reprise est désactivée, pour un dossier exclu ou si
    /// les préférences sont refusées.
    pub fn save_audio_track(&mut self, path: &Path, track_id: u32, now: u64) -> Result<bool, StoreError> {
        self.clock = now;
        if !self.prefs.remember_audio || !self.resume_active() || self.exclusions.excludes(path) {
            return Ok(false);
        }
        if track_id == 0 {
            return Err(StoreError::OutOfRange);
        }
        let key = self.ensure_key()?;
        let id = identify(&key, path).inspect_err(|_| self.journal.record(Event::CryptoFailed, now))?;
        let position_secs = self.resume.get(&id).map_or(0, |e| e.position_secs);
        self.resume.upsert(ResumeEntry { id, position_secs, saved_at: now, audio_track_id: Some(track_id) });
        self.persist_resume()?;
        Ok(true)
    }

    /// Efface la piste audio retenue pour ce fichier (ex. choix ultérieur d'une piste avec langue).
    pub fn clear_audio_track(&mut self, path: &Path) -> Result<(), StoreError> {
        if !self.resume_active() || self.exclusions.excludes(path) {
            return Ok(());
        }
        let Some(key) = self.key else { return Ok(()) };
        let id: ResumeId = identify(&key, path)?;
        let Some(existing) = self.resume.get(&id).copied() else { return Ok(()) };
        if existing.audio_track_id.is_none() {
            return Ok(());
        }
        if existing.position_secs == 0 {
            self.resume.remove(&id);
        } else {
            self.resume.upsert(ResumeEntry { audio_track_id: None, ..existing });
        }
        self.persist_resume()
    }

    /// Efface uniquement `audio_track_id` sur toutes les entrées de `resume.dat`, sans perdre aucune position de
    /// reprise ni aucun horodatage (même en mode privé, comme `clear_resume`). Sur fichier refusé (`fault`), rien
    /// n'est touché sur disque.
    pub fn clear_all_audio_tracks(&mut self) -> Result<(), StoreError> {
        if self.fault.is_none() && self.resume.clear_all_audio_tracks() {
            self.persist_resume()?;
        }
        Ok(())
    }

    /// Oublie l'entrée complète de ce fichier (position de reprise et piste audio retenue).
    pub fn clear_position(&mut self, path: &Path) -> Result<(), StoreError> {
        if !self.resume_active() || self.exclusions.excludes(path) {
            return Ok(());
        }
        let Some(key) = self.key else { return Ok(()) };
        let id: ResumeId = identify(&key, path)?;
        if self.resume.remove(&id) {
            self.persist_resume()?;
        }
        Ok(())
    }

    /// Oublie uniquement la position de reprise (fermeture < 5 s ou fin du flux), en gardant la piste audio retenue.
    pub fn clear_position_only(&mut self, path: &Path) -> Result<(), StoreError> {
        if !self.resume_active() || self.exclusions.excludes(path) {
            return Ok(());
        }
        let Some(key) = self.key else { return Ok(()) };
        let id: ResumeId = identify(&key, path)?;
        let Some(existing) = self.resume.get(&id).copied() else { return Ok(()) };
        if existing.audio_track_id.is_some() {
            if existing.position_secs != 0 {
                self.resume.upsert(ResumeEntry { position_secs: 0, ..existing });
                self.persist_resume()?;
            }
        } else if self.resume.remove(&id) {
            self.persist_resume()?;
        }
        Ok(())
    }

    fn ensure_key(&mut self) -> Result<[u8; system_crypto::KEY_LEN], StoreError> {
        if let Some(key) = self.key {
            return Ok(key);
        }
        let key = system_crypto::random_key().inspect_err(|_| self.journal.record(Event::CryptoFailed, self.clock))?;
        self.write("key", KEY_FILE, &key)?;
        self.key = Some(key);
        Ok(key)
    }

    fn persist_resume(&mut self) -> Result<(), StoreError> {
        if self.resume.is_empty() {
            return fsio::remove_if_exists(&self.dir.join(RESUME_FILE));
        }
        let text = self.resume.render();
        self.write("resume", RESUME_FILE, text.as_bytes())
    }

    // ----- début des vidéos d'un dossier -----

    /// Le début à passer pour ce fichier, en secondes. Quand rien ne doit être écrit (mode privé, dossier exclu,
    /// reprise coupée, préférences ou exclusions illisibles), seule la valeur retenue dans la session compte.
    pub fn intro_start(&self, path: &Path) -> Option<u32> {
        let folder = folder_of(path)?;
        if !self.intro_recorded(path) {
            let folder = normalize(folder);
            return self.session_intros.iter().find(|(name, _)| *name == folder).map(|(_, secs)| *secs);
        }
        let id = identify(self.key.as_ref()?, folder).ok()?;
        self.intros.get(&id).map(|e| e.secs)
    }

    /// Retient le début des vidéos du dossier de ce fichier. `Ok(false)` : pour la session seulement, rien d'écrit.
    pub fn set_intro(&mut self, path: &Path, secs: u32, now: u64) -> Result<bool, StoreError> {
        self.clock = now;
        if !(intro::MIN_SECS..=intro::MAX_SECS).contains(&secs) {
            return Err(StoreError::OutOfRange);
        }
        let folder = folder_of(path).ok_or(StoreError::NotRecordable)?;
        self.forget_session_intro(folder);
        if !self.intro_recorded(path) {
            self.session_intros.push((normalize(folder), secs));
            return Ok(false);
        }
        let key = self.ensure_key()?;
        let id = identify(&key, folder).inspect_err(|_| self.journal.record(Event::CryptoFailed, now))?;
        self.intros.upsert(IntroEntry { folder: id, secs, used_at: now });
        self.persist_intros()?;
        Ok(true)
    }

    /// « Ne plus passer le début ». `Ok(false)` : la session seule est concernée, la valeur écrite reste.
    pub fn clear_intro(&mut self, path: &Path) -> Result<bool, StoreError> {
        let Some(folder) = folder_of(path) else { return Ok(false) };
        self.forget_session_intro(folder);
        if !self.intro_recorded(path) {
            return Ok(false);
        }
        let Some(key) = self.key else { return Ok(true) };
        if self.intros.remove(&identify(&key, folder)?) {
            self.persist_intros()?;
        }
        Ok(true)
    }

    /// Le début vient de servir : repousse sa purge, avec une écriture par jour et par dossier au plus.
    pub fn note_intro_used(&mut self, path: &Path, now: u64) -> Result<(), StoreError> {
        self.clock = now;
        let Some(folder) = folder_of(path) else { return Ok(()) };
        let Some(key) = self.key else { return Ok(()) };
        if !self.intro_recorded(path) {
            return Ok(());
        }
        let Some(&entry) = self.intros.get(&identify(&key, folder)?) else { return Ok(()) };
        if now.saturating_sub(entry.used_at) < INTRO_TOUCH_SECS {
            return Ok(());
        }
        self.intros.upsert(IntroEntry { used_at: now, ..entry });
        self.persist_intros()
    }

    /// Les débuts suivent les règles de la reprise.
    fn intro_recorded(&self, path: &Path) -> bool {
        self.resume_active() && !self.exclusions.excludes(path)
    }

    fn forget_session_intro(&mut self, folder: &Path) {
        let folder = normalize(folder);
        self.session_intros.retain(|(name, _)| *name != folder);
    }

    fn persist_intros(&mut self) -> Result<(), StoreError> {
        if self.intros.is_empty() {
            return fsio::remove_if_exists(&self.dir.join(INTRO_FILE));
        }
        let text = self.intros.render();
        self.write("intro", INTRO_FILE, text.as_bytes())
    }

    fn clear_intros(&mut self) -> Result<(), StoreError> {
        self.intros = IntroCache::default();
        self.session_intros.clear();
        fsio::remove_if_exists(&self.dir.join(INTRO_FILE))
    }

    // ----- récents -----

    /// Ajoute ce fichier en tête des récents. `Ok(false)` si rien n'a été écrit (fonction désactivée, mode
    /// privé, préférences en attente). `Err(NotRecordable)` pour un chemin vide, trop long ou illisible.
    pub fn note_opened(&mut self, path: &Path, now: u64) -> Result<bool, StoreError> {
        self.clock = now;
        if !self.recents_active() || self.exclusions.excludes(path) {
            return Ok(false);
        }
        self.recents.push(path, now)?;
        self.persist_recents()?;
        Ok(true)
    }

    fn persist_recents(&mut self) -> Result<(), StoreError> {
        if self.recents.is_empty() {
            return fsio::remove_if_exists(&self.dir.join(RECENT_FILE));
        }
        let text = self.recents.render();
        self.write("recents", RECENT_FILE, text.as_bytes())
    }

    // ----- exclusion de vie privée (sous-lot 2.7) -----

    /// Les dossiers exclus, sous leur forme canonique (à montrer tels quels dans les préférences).
    pub fn exclusions(&self) -> &[String] {
        self.exclusions.entries()
    }

    /// Le fichier d'exclusion refusé, s'il y en a un : il n'est jamais écrasé, rien n'est enregistré (C102).
    pub fn exclusions_fault(&self) -> Option<ExclusionFault> {
        self.exclusions_fault
    }

    /// Ce fichier est-il dans un dossier exclu (C94) ? Les contournements par sous-dossier, `..`, casse, jonction,
    /// lien symbolique, nom court 8.3 ou lettre de lecteur substituée sont résolus par le système avant la comparaison.
    pub fn is_excluded(&self, path: &Path) -> bool {
        self.exclusions.excludes(path)
    }

    /// Ajoute un dossier à la liste. Les récents qui en viennent sont retirés tout de suite, du disque aussi (C95) ;
    /// la reprise (identifiants hachés, sans chemin) ne se purge pas dossier par dossier : elle n'est plus proposée
    /// pour ces fichiers, et `clear_resume` l'efface entièrement. En mode privé la liste vaut pour la session sans
    /// être écrite (C31). Un fichier d'exclusion refusé n'est jamais écrasé (C102).
    pub fn add_exclusion(&mut self, dir: &Path) -> Result<AddedExclusion, ExclusionError> {
        if self.exclusions_fault.is_some() {
            return Err(ExclusionError::FaultyFile);
        }
        let resolved = ExclusionList::resolve(dir)?;
        let previous = self.exclusions.clone();
        let changed = self.exclusions.add(resolved)?;
        // Les récents d'abord : si la purge échoue, rien n'est écrit et l'état d'avant est rétabli, donc un nouvel
        // essai recommence tout. La liste n'est écrite qu'une fois les chemins exclus retirés du disque.
        let recents_removed = match self.drop_excluded_recents() {
            Ok(removed) => removed,
            Err(error) => {
                self.exclusions = previous;
                return Err(error);
            }
        };
        let outcome = if changed { self.persist_exclusions(previous)? } else { self.exclusions_outcome() };
        Ok(AddedExclusion { outcome, recents_removed })
    }

    /// Retire le dossier de rang `index` : ses fichiers sont de nouveau enregistrés.
    pub fn remove_exclusion(&mut self, index: usize) -> Result<SaveOutcome, ExclusionError> {
        if self.exclusions_fault.is_some() {
            return Err(ExclusionError::FaultyFile);
        }
        let previous = self.exclusions.clone();
        self.exclusions.remove(index)?;
        self.persist_exclusions(previous)
    }

    /// « Réessayer » : relit le fichier d'exclusion, après que l'utilisateur l'a réparé ou supprimé.
    pub fn reload_exclusions(&mut self) {
        self.load_exclusions();
    }

    fn exclusions_outcome(&self) -> SaveOutcome {
        if self.prefs.private_mode { SaveOutcome::NotWritten(NotWritten::PrivateMode) } else { SaveOutcome::Written }
    }

    /// Écrit la liste (ou supprime le fichier quand elle est vide) ; en cas d'échec la liste d'avant est rétablie, pour
    /// que ce que l'interface montre soit ce qui est sur le disque.
    fn persist_exclusions(&mut self, previous: ExclusionList) -> Result<SaveOutcome, ExclusionError> {
        let outcome = self.exclusions_outcome();
        if outcome != SaveOutcome::Written {
            return Ok(outcome);
        }
        let done = if self.exclusions.is_empty() {
            fsio::remove_if_exists(&self.dir.join(EXCLUSIONS_FILE))
        } else {
            self.write("exclusions", EXCLUSIONS_FILE, self.exclusions.render().as_bytes())
        };
        match done {
            Ok(()) => Ok(outcome),
            Err(error) => {
                self.exclusions = previous;
                Err(error.into())
            }
        }
    }

    /// Retire des récents ceux que la liste exclut, y compris sur le disque (même en mode privé : effacer n'écrit
    /// rien de nouveau, et un chemin exclu ne doit pas rester dans le dossier de données).
    fn drop_excluded_recents(&mut self) -> Result<usize, ExclusionError> {
        let before = self.recents.clone();
        let removed = self.recents.remove_where(|path| self.exclusions.excludes(Path::new(path)));
        if removed > 0
            && let Err(error) = self.persist_recents()
        {
            self.recents = before;
            return Err(error.into());
        }
        Ok(removed)
    }

    fn load_exclusions(&mut self) {
        self.exclusions = ExclusionList::default();
        self.exclusions_fault = None;
        let fault = match fsio::read_bounded(&self.dir.join(EXCLUSIONS_FILE), exclusions::MAX_FILE_BYTES) {
            Loaded::Absent => return,
            Loaded::Bytes(bytes) => match ExclusionList::parse(&bytes) {
                Ok(list) => {
                    self.exclusions = list;
                    return;
                }
                Err(fault) => fault,
            },
            Loaded::TooLarge => ExclusionFault::TooLarge,
            Loaded::Unreadable => ExclusionFault::Unreadable,
        };
        self.exclusions_fault = Some(fault);
    }

    // ----- effacement -----

    /// « Effacer les fichiers récents » : la liste et son fichier.
    pub fn clear_recents(&mut self) -> Result<(), StoreError> {
        self.recents = RecentList::default();
        fsio::remove_if_exists(&self.dir.join(RECENT_FILE))
    }

    /// « Effacer la reprise » : les entrées, les débuts par dossier **et la clé locale** (C27) ; une reprise
    /// ultérieure crée une nouvelle clé.
    pub fn clear_resume(&mut self) -> Result<(), StoreError> {
        self.resume = ResumeCache::default();
        self.key = None;
        let first = fsio::remove_if_exists(&self.dir.join(RESUME_FILE));
        let second = fsio::remove_if_exists(&self.dir.join(KEY_FILE));
        first.and(second).and(self.clear_intros())
    }

    /// Entrées, liste et clé locale (C27).
    pub fn erase_playback_data(&mut self) -> Result<(), StoreError> {
        let recents = self.clear_recents();
        recents.and(self.clear_resume())
    }

    /// Efface tout ce que la crate a écrit : réglages, reprise, récents, clé, journal, fichiers temporaires,
    /// puis le dossier s'il est vide. Un fichier étranger dans le dossier n'est jamais supprimé.
    pub fn erase_everything(self) -> Result<(), StoreError> {
        let mut result = Ok(());
        for name in OWNED_FILES {
            result = result.and(fsio::remove_if_exists(&self.dir.join(name)));
            result = result.and(fsio::remove_if_exists(&self.dir.join(format!("{name}.tmp"))));
        }
        self.journal.erase();
        let _ = std::fs::remove_dir(&self.dir);
        result
    }

    // ----- chargement et écriture -----

    fn load_data(&mut self) {
        self.recents = RecentList::default();
        self.resume = ResumeCache::default();
        self.intros = IntroCache::default();
        self.key = None;
        if self.fault.is_some() {
            return;
        }
        self.load_recents();
        self.load_resume();
        self.load_intros();
    }

    fn load_recents(&mut self) {
        let path = self.dir.join(RECENT_FILE);
        if !self.prefs.recents {
            let _ = fsio::remove_if_exists(&path);
            return;
        }
        match fsio::read_bounded(&path, recent::MAX_FILE_BYTES) {
            Loaded::Absent => {}
            Loaded::Bytes(bytes) => match RecentList::parse(&bytes) {
                Ok(list) => self.recents = list,
                Err(_) => self.discard(CacheKind::Recents),
            },
            Loaded::TooLarge | Loaded::Unreadable => self.discard(CacheKind::Recents),
        }
        if self.recents.purge() && self.recording_allowed() {
            let _ = self.persist_recents();
        }
    }

    fn load_resume(&mut self) {
        let path = self.dir.join(RESUME_FILE);
        if !self.prefs.resume {
            let _ = fsio::remove_if_exists(&path);
            return;
        }
        match fsio::read_bounded(&self.dir.join(KEY_FILE), system_crypto::KEY_LEN) {
            Loaded::Absent => {}
            Loaded::Bytes(bytes) => match <[u8; system_crypto::KEY_LEN]>::try_from(bytes.as_slice()) {
                Ok(key) => self.key = Some(key),
                Err(_) => self.discard(CacheKind::Key),
            },
            Loaded::TooLarge | Loaded::Unreadable => self.discard(CacheKind::Key),
        }
        match fsio::read_bounded(&path, resume::MAX_FILE_BYTES) {
            Loaded::Absent => {}
            Loaded::Bytes(bytes) => match ResumeCache::parse(&bytes) {
                // Des identifiants sans clé sont illisibles : on les jette plutôt que de les garder.
                Ok(cache) if self.key.is_some() => self.resume = cache,
                Ok(_) | Err(_) => self.discard(CacheKind::Resume),
            },
            Loaded::TooLarge | Loaded::Unreadable => self.discard(CacheKind::Resume),
        }
        let audio_cleared = !self.prefs.remember_audio && self.resume.clear_all_audio_tracks();
        let purged = self.resume.purge(self.clock) && self.recording_allowed();
        if audio_cleared || purged {
            let _ = self.persist_resume();
        }
    }

    /// Après [`Store::load_resume`], qui lit la clé.
    fn load_intros(&mut self) {
        let path = self.dir.join(INTRO_FILE);
        if !self.prefs.resume {
            let _ = fsio::remove_if_exists(&path);
            return;
        }
        let loaded = match fsio::read_bounded(&path, intro::MAX_FILE_BYTES) {
            Loaded::Absent => return,
            Loaded::Bytes(bytes) => IntroCache::parse(&bytes).ok(),
            Loaded::TooLarge | Loaded::Unreadable => None,
        };
        match loaded {
            Some(cache) if self.key.is_some() => self.intros = cache,
            _ => {
                self.discard(CacheKind::Intro);
                // Gardé, il resterait à côté d'une clé qui ne le lit pas ; rien n'est touché en mode privé.
                if self.recording_allowed() {
                    let _ = fsio::remove_if_exists(&path);
                }
                return;
            }
        }
        if self.intros.purge(self.clock) && self.recording_allowed() {
            let _ = self.persist_intros();
        }
    }

    /// Signale un événement fixe au journal (jamais en mode privé ni avec un fichier de préférences fautif : rien
    /// n'est écrit alors). Pour les échecs que le programme ne peut pas montrer à l'utilisateur.
    pub fn report(&self, event: Event) {
        if self.recording_allowed() {
            self.journal.record(event, self.clock);
        }
    }

    fn discard(&mut self, kind: CacheKind) {
        self.discarded.push(kind);
        let event = match kind {
            CacheKind::Resume => Event::ResumeCacheDiscarded,
            CacheKind::Recents => Event::RecentsDiscarded,
            CacheKind::Key => Event::KeyDiscarded,
            CacheKind::Intro => Event::IntroDiscarded,
        };
        if self.recording_allowed() {
            self.journal.record(event, self.clock);
        }
    }

    /// Écriture atomique d'un fichier de données ; un échec est journalisé sans chemin.
    fn write(&self, what: &'static str, name: &str, bytes: &[u8]) -> Result<(), StoreError> {
        fsio::write_atomic(&self.dir, name, bytes).inspect_err(|error| {
            if let StoreError::Io(kind) = error {
                self.journal.record(Event::WriteFailed(what, *kind), self.clock);
            }
        })
    }
}
