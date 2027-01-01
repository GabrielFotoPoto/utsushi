//! Pilotage de la mesure de sonie confinée (#7) : parallèle à la lecture, annulable et protégée par numéro d'époque.
//!
//! - Ne bloque jamais l'ouverture ni la lecture : la mesure tourne dans un fil dédié qui appelle
//!   [`measure_file_confined_cancellable`].
//! - Un changement de fichier ou de piste annule immédiatement l'analyse précédente et incrémente l'époque :
//!   tout résultat tardif de l'ancienne époque est ignoré.
//! - À la fermeture du fichier ou du lecteur (`cancel_and_wait` / `Drop`), tout fil de mesure encore actif est
//!   annulé et joint pour qu'aucun processus `utsushi-audio --measure` ne reste en vie.
//! - Aucun chemin ni nom de fichier n'apparaît dans `Debug` (C29).
#![forbid(unsafe_code)]

use std::fmt;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use utsushi_audio::measure::{measure_file_confined_cancellable, revalidate_measure};
use utsushi_audio::normalize::{
    DEFAULT_TARGET_LUFS, LoudnessMeasure, MAX_TARGET_LUFS, MIN_TARGET_LUFS, normalization_gain_db,
};
use utsushi_ipc::limits::AUDIO_MEASURE_TIMEOUT;
use utsushi_store::Preferences;

#[cfg(windows)]
type MeasureHost = utsushi_process::Supervisor;
#[cfg(target_os = "macos")]
type MeasureHost = utsushi_process::Launcher;

/// Réglages de normalisation courants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizationSettings {
    pub enabled: bool,
    pub target_lufs: f32,
}

impl Default for NormalizationSettings {
    fn default() -> Self {
        Self { enabled: true, target_lufs: DEFAULT_TARGET_LUFS }
    }
}

impl NormalizationSettings {
    #[must_use]
    pub fn from_prefs(prefs: &Preferences) -> Self {
        Self {
            enabled: prefs.audio_normalize,
            target_lufs: f32::from(prefs.audio_normalize_target).clamp(MIN_TARGET_LUFS, MAX_TARGET_LUFS),
        }
    }
}

/// État observable de la normalisation pour le fichier / la piste en cours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NormalizationStatus {
    /// Case décochée : aucune analyse, son bit-exact.
    #[default]
    Off,
    /// Analyse confinée en cours sur la piste active.
    Analyzing,
    /// Gain non nul (après arrondi au dB entier) appliqué à la piste active.
    Applied { gain_db: i8 },
    /// Analyse terminée sans effet (silence, < -50 LUFS, erreur, délai dépassé, > 7 min sans saut, ou gain 0 dB).
    NoEffect,
}

/// Exécuteur de mesure de sonie (processus confiné en production, bouchon synchrone ou contrôlé dans les tests).
pub trait MeasureRunner: Send + Sync + 'static {
    fn measure(&self, file: File, track_id: Option<u32>, cancelled: Arc<AtomicBool>) -> Option<LoudnessMeasure>;
}

/// Exécuteur de production : lance `utsushi-audio --measure` confiné via le superviseur.
pub struct ConfinedMeasureRunner {
    supervisor: Arc<MeasureHost>,
    audio_exe: PathBuf,
}

impl ConfinedMeasureRunner {
    #[must_use]
    pub fn new(supervisor: Arc<MeasureHost>, audio_exe: PathBuf) -> Self {
        Self { supervisor, audio_exe }
    }
}

impl fmt::Debug for ConfinedMeasureRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfinedMeasureRunner").finish_non_exhaustive()
    }
}

impl MeasureRunner for ConfinedMeasureRunner {
    fn measure(&self, file: File, track_id: Option<u32>, cancelled: Arc<AtomicBool>) -> Option<LoudnessMeasure> {
        measure_file_confined_cancellable(
            &self.supervisor,
            &self.audio_exe,
            &file,
            track_id,
            AUDIO_MEASURE_TIMEOUT,
            &cancelled,
        )
    }
}

struct MeasureSource {
    file: File,
    track_id: Option<u32>,
}

struct ActiveJob {
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

struct MeasureResult {
    epoch: u64,
    measure: Option<LoudnessMeasure>,
}

/// Résultat d'une transition d'état à appliquer au pipeline audio et à annoncer à l'interface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizationUpdate {
    pub gain_db: f32,
    pub status: NormalizationStatus,
}

/// Orchestre la mesure de sonie parallèle pour la session courante.
pub struct NormalizationController {
    runner: Arc<dyn MeasureRunner>,
    settings: NormalizationSettings,
    epoch: u64,
    source: Option<MeasureSource>,
    /// `None` : pas encore de résultat pour la source courante ; `Some(m)` : résultat revalidé (`None` si sans effet).
    measured: Option<Option<LoudnessMeasure>>,
    status: NormalizationStatus,
    active_job: Option<ActiveJob>,
    retiring: Vec<JoinHandle<()>>,
    tx: mpsc::Sender<MeasureResult>,
    rx: mpsc::Receiver<MeasureResult>,
}

impl fmt::Debug for NormalizationController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizationController")
            .field("settings", &self.settings)
            .field("epoch", &self.epoch)
            .field("has_source", &self.source.is_some())
            .field("has_measure", &self.measured.is_some())
            .field("status", &self.status)
            .field("job_running", &self.active_job.is_some())
            .field("retiring_count", &self.retiring.len())
            .finish()
    }
}

impl NormalizationController {
    #[must_use]
    pub fn new(settings: NormalizationSettings, runner: Arc<dyn MeasureRunner>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            runner,
            settings,
            epoch: 0,
            source: None,
            measured: None,
            status: if settings.enabled { NormalizationStatus::NoEffect } else { NormalizationStatus::Off },
            active_job: None,
            retiring: Vec::new(),
            tx,
            rx,
        }
    }

    #[must_use]
    pub fn status(&self) -> NormalizationStatus {
        self.status
    }

    #[must_use]
    pub fn settings(&self) -> NormalizationSettings {
        self.settings
    }

    /// Démarre la gestion d'une nouvelle source (nouveau fichier, nouvelle piste interne ou piste externe).
    /// Annule immédiatement toute analyse précédente sans bloquer et renvoie le gain initial (0 dB) et le statut.
    pub fn start_source(&mut self, file: &File, track_id: Option<u32>) -> NormalizationUpdate {
        self.retire_active_job();
        self.reap_retiring();
        self.epoch = self.epoch.wrapping_add(1);
        self.measured = None;
        self.source = file.try_clone().ok().map(|f| MeasureSource { file: f, track_id });

        if !self.settings.enabled {
            self.status = NormalizationStatus::Off;
            return NormalizationUpdate { gain_db: 0.0, status: self.status };
        }

        if self.spawn_job() {
            self.status = NormalizationStatus::Analyzing;
        } else {
            self.measured = Some(None);
            self.status = NormalizationStatus::NoEffect;
        }
        NormalizationUpdate { gain_db: 0.0, status: self.status }
    }

    /// Annule toute analyse en cours sans bloquer et efface la source et la mesure courantes
    /// (gain 0 dB, statut `NoEffect` si activé ou `Off` sinon).
    pub fn clear_source(&mut self) -> NormalizationUpdate {
        self.retire_active_job();
        self.reap_retiring();
        self.epoch = self.epoch.wrapping_add(1);
        self.source = None;
        self.measured = None;
        self.status = if self.settings.enabled { NormalizationStatus::NoEffect } else { NormalizationStatus::Off };
        NormalizationUpdate { gain_db: 0.0, status: self.status }
    }

    /// Annule toute analyse en cours et attend la fin réelle de tous les fils de mesure (fermeture fichier / Utsushi).
    pub fn cancel_and_wait(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.source = None;
        self.measured = None;
        self.status = if self.settings.enabled { NormalizationStatus::NoEffect } else { NormalizationStatus::Off };
        if let Some(mut job) = self.active_job.take() {
            job.cancelled.store(true, Ordering::Release);
            if let Some(handle) = job.handle.take() {
                let _ = handle.join();
            }
        }
        for handle in self.retiring.drain(..) {
            let _ = handle.join();
        }
        while self.rx.try_recv().is_ok() {}
    }

    /// Met à jour les réglages utilisateur (`audio_normalize`, `audio_normalize_target`).
    pub fn update_settings(&mut self, settings: NormalizationSettings) -> Option<NormalizationUpdate> {
        if self.settings == settings {
            return None;
        }
        let was_enabled = self.settings.enabled;
        self.settings = settings;

        if !settings.enabled {
            self.retire_active_job();
            self.reap_retiring();
            self.epoch = self.epoch.wrapping_add(1);
            // Si une mesure avait déjà été obtenue, on la conserve pour la réactiver instantanément si recoché.
            self.status = NormalizationStatus::Off;
            return Some(NormalizationUpdate { gain_db: 0.0, status: self.status });
        }

        if self.source.is_none() {
            self.status = NormalizationStatus::NoEffect;
            return None;
        }

        if let Some(measure) = self.measured {
            return Some(self.apply_measure(measure));
        }

        if !was_enabled {
            self.retire_active_job();
            self.epoch = self.epoch.wrapping_add(1);
            if self.spawn_job() {
                self.status = NormalizationStatus::Analyzing;
            } else {
                self.measured = Some(None);
                self.status = NormalizationStatus::NoEffect;
            }
            return Some(NormalizationUpdate { gain_db: 0.0, status: self.status });
        }

        // Analyse déjà en cours : la nouvelle cible sera appliquée dès l'arrivée du résultat.
        None
    }

    /// Collecte un éventuel résultat de mesure terminé et ignore tout résultat d'une époque antérieure.
    pub fn poll(&mut self) -> Option<NormalizationUpdate> {
        self.reap_retiring();
        let mut latest: Option<Option<LoudnessMeasure>> = None;
        while let Ok(res) = self.rx.try_recv() {
            if res.epoch == self.epoch {
                latest = Some(res.measure);
            }
        }
        let raw_measure = latest?;
        self.retire_active_job();
        // Défense en profondeur : revalidation stricte côté contrôleur même si le runner l'a déjà faite.
        let valid = raw_measure.and_then(|m| revalidate_measure(m.integrated_lufs, m.true_peak_dbtp));
        self.measured = Some(valid);
        if !self.settings.enabled {
            self.status = NormalizationStatus::Off;
            return None;
        }
        Some(self.apply_measure(valid))
    }

    fn apply_measure(&mut self, measure: Option<LoudnessMeasure>) -> NormalizationUpdate {
        let gain_db = measure.map_or(0.0, |m| normalization_gain_db(m, self.settings.target_lufs));
        let rounded = gain_db.round() as i8;
        self.status = if rounded == 0 {
            NormalizationStatus::NoEffect
        } else {
            NormalizationStatus::Applied { gain_db: rounded }
        };
        NormalizationUpdate { gain_db, status: self.status }
    }

    fn spawn_job(&mut self) -> bool {
        let Some(source) = self.source.as_ref() else {
            return false;
        };
        let Ok(file) = source.file.try_clone() else {
            return false;
        };
        let track_id = source.track_id;
        let epoch = self.epoch;
        let cancelled = Arc::new(AtomicBool::new(false));
        let job_cancelled = Arc::clone(&cancelled);
        let runner = Arc::clone(&self.runner);
        let tx = self.tx.clone();
        let Ok(handle) = thread::Builder::new().name("utsushi-measure".into()).spawn(move || {
            let measure = runner.measure(file, track_id, job_cancelled);
            let _ = tx.send(MeasureResult { epoch, measure });
        }) else {
            return false;
        };
        self.active_job = Some(ActiveJob { cancelled, handle: Some(handle) });
        true
    }

    fn retire_active_job(&mut self) {
        if let Some(mut job) = self.active_job.take() {
            job.cancelled.store(true, Ordering::Release);
            if let Some(handle) = job.handle.take() {
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    self.retiring.push(handle);
                }
            }
        }
    }

    fn reap_retiring(&mut self) {
        let mut i = 0;
        while i < self.retiring.len() {
            if self.retiring[i].is_finished() {
                let handle = self.retiring.swap_remove(i);
                let _ = handle.join();
            } else {
                i += 1;
            }
        }
    }
}

impl Drop for NormalizationController {
    fn drop(&mut self) {
        self.cancel_and_wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    fn dummy_file() -> File {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("utsushi-norm-test-{}-{id}.tmp", std::process::id()));
        std::fs::write(&path, b"test").expect("ecriture fichier temporaire");
        let file = File::open(&path).expect("ouverture fichier temporaire");
        let _ = std::fs::remove_file(&path);
        file
    }

    struct StubRunner {
        calls: AtomicUsize,
        tracks: Mutex<Vec<Option<u32>>>,
        reply: Mutex<Option<LoudnessMeasure>>,
        delay: Duration,
    }

    impl StubRunner {
        fn new(reply: Option<LoudnessMeasure>, delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                tracks: Mutex::new(Vec::new()),
                reply: Mutex::new(reply),
                delay,
            })
        }
    }

    impl MeasureRunner for StubRunner {
        fn measure(&self, _file: File, track_id: Option<u32>, cancelled: Arc<AtomicBool>) -> Option<LoudnessMeasure> {
            self.tracks.lock().expect("lock").push(track_id);
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                let start = Instant::now();
                while start.elapsed() < self.delay {
                    if cancelled.load(Ordering::Acquire) {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
            if cancelled.load(Ordering::Acquire) {
                return None;
            }
            *self.reply.lock().expect("lock")
        }
    }

    fn wait_poll(ctrl: &mut NormalizationController) -> NormalizationUpdate {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(update) = ctrl.poll() {
                return update;
            }
            assert!(Instant::now() < deadline, "timeout en attente de poll()");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn given_disabled_when_opening_file_then_no_analysis_is_launched() {
        let runner =
            StubRunner::new(Some(LoudnessMeasure { integrated_lufs: -30.0, true_peak_dbtp: -15.0 }), Duration::ZERO);
        let mut ctrl =
            NormalizationController::new(NormalizationSettings { enabled: false, target_lufs: -18.0 }, runner.clone());
        let file = dummy_file();
        let update = ctrl.start_source(&file, Some(1));
        assert_eq!(update.gain_db, 0.0);
        assert_eq!(update.status, NormalizationStatus::Off);
        assert_eq!(runner.calls.load(Ordering::SeqCst), 0);
        assert!(ctrl.poll().is_none());
    }

    #[test]
    fn given_invalid_or_failed_measure_when_polled_then_gain_is_zero_and_no_effect() {
        for bad in [
            None,
            Some(LoudnessMeasure { integrated_lufs: f32::NAN, true_peak_dbtp: -10.0 }),
            Some(LoudnessMeasure { integrated_lufs: f32::INFINITY, true_peak_dbtp: -10.0 }),
            Some(LoudnessMeasure { integrated_lufs: -80.0, true_peak_dbtp: -10.0 }),
            Some(LoudnessMeasure { integrated_lufs: -55.0, true_peak_dbtp: -30.0 }),
        ] {
            let runner = StubRunner::new(bad, Duration::ZERO);
            let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
            let file = dummy_file();
            let start = ctrl.start_source(&file, None);
            assert_eq!(start.status, NormalizationStatus::Analyzing);
            let res = wait_poll(&mut ctrl);
            assert_eq!(res.gain_db, 0.0);
            assert_eq!(res.status, NormalizationStatus::NoEffect);
        }
    }

    #[test]
    fn given_late_result_from_previous_file_when_new_file_starts_then_late_result_is_ignored() {
        let runner = StubRunner::new(
            Some(LoudnessMeasure { integrated_lufs: -30.0, true_peak_dbtp: -15.0 }),
            Duration::from_millis(80),
        );
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let file1 = dummy_file();
        let file2 = dummy_file();

        let _ = ctrl.start_source(&file1, Some(1));
        // Attendre que le premier fil ait effectivement demarre pour eviter toute course d'ordonnancement.
        let deadline = Instant::now() + Duration::from_secs(2);
        while runner.calls.load(Ordering::SeqCst) < 1 {
            assert!(Instant::now() < deadline, "timeout en attente du demarrage du premier fil");
            thread::sleep(Duration::from_millis(2));
        }
        // On passe au fichier 2 avant que le resultat du fichier 1 n'arrive.
        *runner.reply.lock().expect("lock") = Some(LoudnessMeasure { integrated_lufs: -12.0, true_peak_dbtp: -2.0 });
        let start2 = ctrl.start_source(&file2, Some(2));
        assert_eq!(start2.gain_db, 0.0);
        assert_eq!(start2.status, NormalizationStatus::Analyzing);

        let res = wait_poll(&mut ctrl);
        assert_eq!(res.gain_db, -6.0);
        assert_eq!(res.status, NormalizationStatus::Applied { gain_db: -6 });
        assert_eq!(*runner.tracks.lock().expect("lock"), vec![Some(1), Some(2)]);
    }

    #[test]
    fn given_applied_measure_when_target_changes_then_gain_recomputes_without_reanalyzing() {
        let runner =
            StubRunner::new(Some(LoudnessMeasure { integrated_lufs: -24.0, true_peak_dbtp: -12.0 }), Duration::ZERO);
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner.clone());
        let file = dummy_file();
        let _ = ctrl.start_source(&file, None);
        let res = wait_poll(&mut ctrl);
        assert_eq!(res.gain_db, 6.0);
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        let updated =
            ctrl.update_settings(NormalizationSettings { enabled: true, target_lufs: -16.0 }).expect("update");
        assert_eq!(updated.gain_db, 8.0);
        assert_eq!(updated.status, NormalizationStatus::Applied { gain_db: 8 });
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn given_running_analysis_when_cancel_and_wait_then_job_stops_promptly() {
        let runner = StubRunner::new(
            Some(LoudnessMeasure { integrated_lufs: -24.0, true_peak_dbtp: -12.0 }),
            Duration::from_secs(5),
        );
        let mut ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
        let file = dummy_file();
        let _ = ctrl.start_source(&file, None);

        let before = Instant::now();
        ctrl.cancel_and_wait();
        assert!(before.elapsed() < Duration::from_secs(1), "l'annulation doit interrompre la mesure rapidement");
        assert!(ctrl.poll().is_none());
    }

    #[test]
    fn given_controller_when_formatted_with_debug_then_no_path_or_filename_leaks() {
        let runner = StubRunner::new(None, Duration::ZERO);
        let ctrl = NormalizationController::new(NormalizationSettings::default(), runner);
        let dbg = format!("{ctrl:?}");
        assert!(!dbg.contains("utsushi-norm-test"), "{dbg}");
        assert!(!dbg.contains(":\\"), "{dbg}");
    }
}
