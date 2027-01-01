//! Branchement du processus audio confiné (`utsushi-audio.exe`, lot son S.3).
//!
//! - Confinement strict AppContainer `utsushi.audio` (`Policies::STRICT`, aucune capacité supplémentaire).
//! - Section mémoire partagée PCM anonyme créée par le principal (`PcmRingReader`, lecture seule) et
//!   accordée au fils en écriture seule via `Supervisor::spawn_with_section`.
//! - Rééchantillonnage `rubato` (`PcmResampler`) et sortie WASAPI partagée (`WasapiOutput`) côté principal.
//! - Isolation complète : toute erreur ou panne du fils audio (Opus, DTS, crash, trame invalide,
//!   `NaN`/`Inf`) arrête proprement le fils audio et remonte un `ErrorKind` attribué au son, sans jamais
//!   interrompre la lecture vidéo.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_audio::{
    AudioOutputError, CENTER_BOOST_DEFAULT_DB, Downmixer, EQ_BANDS, Equalizer, EqualizerPreset, MAX_OUTPUT_LATENCY_US,
    NightCompressor, NightStrength, NormalizationGain, PcmError, PcmFormat, PcmResampler, PcmRingReader, RingError,
    StopGate, TimeStretch, TruePeakLimiter, ValidatedPcmBlock, WasapiOutput, downmix_to_stereo,
    is_supported_channel_count,
};

/// Réglages de traitement audio appliqués dans la chaîne PCM (lot Son 0.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioProcessing {
    pub clear_voices: bool,
    pub clear_voices_db: u8,
    pub night_mode: bool,
    pub night_strength: NightStrength,
    /// Gains des bandes de l'égaliseur en dB ; tous à zéro : « Plat ».
    pub equalizer_db: [i8; EQ_BANDS],
}

impl Default for AudioProcessing {
    fn default() -> Self {
        Self {
            clear_voices: false,
            clear_voices_db: CENTER_BOOST_DEFAULT_DB,
            night_mode: false,
            night_strength: NightStrength::Medium,
            equalizer_db: [0; EQ_BANDS],
        }
    }
}

impl AudioProcessing {
    /// Convertit les réglages de `utsushi-store` en configuration DSP temps réel.
    pub fn from_prefs(prefs: &utsushi_store::Preferences) -> Self {
        let night_strength = match prefs.audio_night_strength {
            utsushi_store::prefs::NightStrength::Light => NightStrength::Light,
            utsushi_store::prefs::NightStrength::Medium => NightStrength::Medium,
            utsushi_store::prefs::NightStrength::Strong => NightStrength::Strong,
        };
        Self {
            clear_voices: prefs.audio_clear_voices,
            clear_voices_db: prefs.audio_clear_voices_db,
            night_mode: prefs.audio_night_mode,
            night_strength,
            equalizer_db: equalizer_db_of(prefs.audio_equalizer),
        }
    }

    fn effective_center_boost_db(self) -> f32 {
        if self.clear_voices { f32::from(self.clear_voices_db) } else { 0.0 }
    }
}
/// Gains d'un réglage enregistré : ceux du préréglage, ou ceux choisis.
pub(crate) fn equalizer_db_of(setting: utsushi_store::prefs::EqualizerSetting) -> [i8; EQ_BANDS] {
    use utsushi_store::prefs::EqualizerSetting as Setting;
    let preset = match setting {
        Setting::Custom(gains) => return gains,
        Setting::Flat => EqualizerPreset::Flat,
        Setting::Voice => EqualizerPreset::Voice,
        Setting::Bass => EqualizerPreset::Bass,
        Setting::SoftTreble => EqualizerPreset::SoftTreble,
        Setting::SmallSpeakers => EqualizerPreset::SmallSpeakers,
    };
    preset.gains().map(|g| g as i8)
}
#[cfg(windows)]
use utsushi_ipc::Peer;
use utsushi_ipc::{AudioRingInit, ErrorCode, Message, SeekMode};
#[cfg(windows)]
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event as ChildEvent, Failure, Policies, SendError, SpawnError,
    Supervisor, Timeouts,
};
#[cfg(target_os = "macos")]
use utsushi_process::{
    Child, ChildRole, ChildSpec, Event as ChildEvent, Failure, Launcher as Supervisor, SendError, SpawnError, Timeouts,
};
use utsushi_ui::ErrorKind;
use utsushi_ui::seek::SeekGate;

/// Capacité de la section mémoire partagée PCM (512 Kio pour la marge 5.1/7.1, bornée sous `MAX_AUDIO_RING_BYTES` = 4 Mio).
pub const AUDIO_RING_CAPACITY_BYTES: u32 = 512 * 1024;

#[cfg(feature = "test-hooks")]
static INJECT_REOPEN_FAILURE: AtomicBool = AtomicBool::new(false);

/// Instantane coherent de la telemetrie de test des blocs PCM recus et du dernier saut envoye.
#[cfg(feature = "test-hooks")]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AudioBlockTelemetry {
    pub blocks_received: u64,
    pub last_block_epoch: u32,
    pub last_block_pts_us: i64,
    pub last_seek_epoch: u32,
    pub last_seek_target_us: i64,
}

#[cfg(feature = "test-hooks")]
impl AudioBlockTelemetry {
    const EMPTY: Self = Self {
        blocks_received: 0,
        last_block_epoch: 0,
        last_block_pts_us: -1,
        last_seek_epoch: 0,
        last_seek_target_us: -1,
    };
}

#[cfg(feature = "test-hooks")]
static AUDIO_BLOCK_TELEMETRY: Mutex<AudioBlockTelemetry> = Mutex::new(AudioBlockTelemetry::EMPTY);

/// Force l'echec de la prochaine reouverture de fichier sur le fil pilote audio (test uniquement).
#[cfg(feature = "test-hooks")]
pub fn fail_next_audio_reopen() {
    INJECT_REOPEN_FAILURE.store(true, Ordering::Release);
}

/// Reinitialise la telemetrie de test des blocs PCM recus et des sauts envoyes.
#[cfg(feature = "test-hooks")]
pub fn reset_audio_block_telemetry() {
    let mut guard = AUDIO_BLOCK_TELEMETRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = AudioBlockTelemetry::EMPTY;
}

/// Retourne un instantane coherent `(bloc, epoque du dernier saut, cible du dernier saut)` (test uniquement).
#[cfg(feature = "test-hooks")]
pub fn audio_block_telemetry_snapshot() -> AudioBlockTelemetry {
    *AUDIO_BLOCK_TELEMETRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Retourne `(blocks_received, last_epoch, last_pts_us)` pour le dernier bloc PCM valide recu (test uniquement).
#[cfg(feature = "test-hooks")]
pub fn last_audio_block_telemetry() -> (u64, u32, i64) {
    let snap = audio_block_telemetry_snapshot();
    (snap.blocks_received, snap.last_block_epoch, snap.last_block_pts_us)
}

fn reopen_audio_file(file: &File) -> io::Result<File> {
    #[cfg(feature = "test-hooks")]
    if INJECT_REOPEN_FAILURE.swap(false, Ordering::AcqRel) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected audio reopen failure"));
    }
    utsushi_process::reopen_read_only(file)
}

/// Nombre maximal de messages audio drainés par tour du moteur pour ne jamais affamer la vidéo.
const MAX_AUDIO_EVENTS_PER_POLL: usize = 8;

/// Cadence d'attente du fil audio dédié quand aucune commande n'arrive.
const AUDIO_THREAD_POLL: Duration = Duration::from_millis(5);
/// Attente du bloc suivant, au plus et par tour, une fois le précédent rendu : le fils n'en envoie qu'un à la fois. Sans
/// elle, un tour ne prend qu'un bloc de 20 ms, et la sortie se vide si [`AUDIO_THREAD_POLL`] dure plus longtemps.
const REFILL_WAIT: Duration = Duration::from_millis(5);
/// Délai entre deux tentatives de réouverture du périphérique après une perte.
const RECOVERY_RETRY_INTERVAL: Duration = Duration::from_millis(100);
/// Au-delà, une perte de périphérique qui ne se récupère pas devient une panne audio signalée.
const RECOVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// Pilotage du son depuis le moteur de lecture (`AudioThread` en production, `AudioPipeline` dans les tests synchrones).
pub trait AudioControl {
    fn set_paused(&mut self, paused: bool);
    fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind>;
    fn set_volume(&mut self, percent: i32);
    /// Met à jour les réglages de traitement audio temps réel (Voix claires, Mode nuit).
    fn set_processing(&mut self, _processing: AudioProcessing) {}
    /// Règle le gain de normalisation entre fichiers (#7), en dB.
    fn set_normalization_gain_db(&mut self, _gain_db: f32) {}
    /// Remet le gain de normalisation à 0 dB immédiatement (nouvelle piste).
    fn reset_normalization(&mut self) {}
    /// Vitesse à laquelle le son est joué désormais, en pour cent. Toujours suivie d'un saut : ce qui attendait dans la
    /// sortie avait été préparé à l'ancienne vitesse.
    fn set_rate(&mut self, _percent: i32) {}
    fn rate_percent(&self) -> i32 {
        100
    }
    fn poll(&mut self, file: &File) -> Result<(), ErrorKind>;
    /// Position média courante de l'horloge audio maître, si elle est disponible.
    fn clock_position_us(&self) -> Option<i64> {
        None
    }
    /// Vrai lorsque le flux audio est terminé et que la sortie a consommé tous les échantillons.
    fn clock_finished(&self) -> bool {
        false
    }
    /// Nombre de blocs PCM reçus du fils audio : zéro tant que rien n'a joué (l'ouverture a pu échouer).
    fn blocks_received(&self) -> u64 {
        0
    }
    /// Nombre de canaux d'entrée de la piste audio jouée (0 si le format n'est pas encore connu).
    fn input_channels(&self) -> u8 {
        0
    }
    /// Demande la bascule vers la piste audio `track_id` du conteneur (M.1) ; l'issue vient par `take_track_result`.
    fn select_track(&mut self, _track_id: u32) {}
    /// Issue d'une bascule demandée : la piste jouée, ou la raison du refus (la piste précédente continue).
    fn take_track_result(&mut self) -> Option<Result<u32, ErrorKind>> {
        None
    }
    /// Comme `select_track`, avec la position de l'image montrée : la piste reprend là si le son n'en donne plus.
    fn select_track_at(&mut self, track_id: u32, _shown_us: i64) {
        self.select_track(track_id);
    }
    /// Vrai quand le fils a tout lu : le tampon est prêt même si aucun bloc n'est venu.
    fn has_ended(&self) -> bool {
        false
    }
    /// Le fils s'est arrêté de lui-même parce que son décodeur ne rendait pas la main.
    fn decoder_stuck(&self) -> bool {
        false
    }
    /// Position dans le film où finit le dernier son reçu depuis le dernier saut.
    fn received_end_us(&self) -> Option<i64> {
        None
    }
    /// Drapeau passant à `true` une fois le pilote et son processus enfant réellement arrêtés.
    /// `None` indique un arrêt synchrone immédiat au `Drop` (implémentations de test).
    fn exit_flag(&self) -> Option<Arc<AtomicBool>> {
        None
    }
}

/// Genre d'avis pour une bascule de piste refusée par le fils (la piste précédente continue).
fn audio_track_refusal_kind(code: ErrorCode) -> ErrorKind {
    match code {
        ErrorCode::UnsupportedAudio | ErrorCode::UnsupportedAudioAc3 => ErrorKind::UnsupportedAudio,
        _ => ErrorKind::AudioStopped,
    }
}

/// Descripteur de lancement du fils audio : profil AppContainer dédié `utsushi.audio`, `Policies::STRICT`,
/// sans capacité ni élargissement de droits (D10, CS3).
#[cfg(windows)]
pub fn audio_child_spec(exe: PathBuf) -> ChildSpec {
    ChildSpec {
        exe,
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    }
}

/// Descripteur de lancement du fils audio : le profil Seatbelt de son rôle, sous 32 Mio.
#[cfg(target_os = "macos")]
pub fn audio_child_spec(exe: PathBuf) -> ChildSpec {
    ChildSpec { exe, args: Vec::new(), role: ChildRole::Audio }
}

/// Attribue une défaillance du fils audio au son (jamais une erreur vidéo générique).
pub fn audio_error_kind(failure: &Failure) -> ErrorKind {
    match failure {
        Failure::Reported(ErrorCode::UnsupportedAudioAc3) => ErrorKind::UnsupportedAudioAc3,
        Failure::Reported(ErrorCode::UnsupportedAudio) => ErrorKind::UnsupportedAudio,
        Failure::IncompatibleHandshake(_) => ErrorKind::Incompatible,
        failure if failure.is_incompatible() => ErrorKind::Incompatible,
        _ => ErrorKind::AudioStopped,
    }
}

pub fn audio_send_error_kind(error: &SendError) -> ErrorKind {
    match error {
        SendError::Dead(failure) => audio_error_kind(failure),
        SendError::Refused(_) | SendError::Handoff(_) => ErrorKind::AudioStopped,
    }
}

pub fn audio_spawn_error_kind(error: &SpawnError) -> ErrorKind {
    match error {
        #[cfg(windows)]
        SpawnError::ExecutableUnreadableByAppContainer => ErrorKind::SandboxFolderUnreadable,
        _ => ErrorKind::AudioStopped,
    }
}

/// Adapte le nombre de canaux d'un flux PCM f32 entrelacé vers le format de la sortie WASAPI (1 ou 2 canaux).
///
/// - Mono et stéréo (`1` ou `2` canaux) : inchangés au bit près vers stéréo/mono identique (B6).
/// - 5.1 (`6` canaux) et 7.1 (`8` canaux) : downmix ITU-R BS.775 avec écrêtage doux (`downmix_to_stereo`).
/// - Dispositions non prises en charge (`3`, `4`, `5`, `7` canaux) : refusées (aucune copie silencieuse de L/R seuls, B5).
pub fn adapt_channels(samples: &[f32], in_ch: u8, out_ch: u8, dst: &mut Vec<f32>) -> Result<(), PcmError> {
    dst.clear();
    if !is_supported_channel_count(in_ch) {
        return Err(PcmError::InvalidChannels(in_ch));
    }
    if !matches!(out_ch, 1 | 2) {
        return Err(PcmError::InvalidChannels(out_ch));
    }
    if in_ch == out_ch {
        dst.extend_from_slice(samples);
        return Ok(());
    }
    let in_c = usize::from(in_ch);
    let out_c = usize::from(out_ch);
    let frames = samples.len() / in_c;
    dst.reserve(frames.saturating_mul(out_c));
    match (in_ch, out_ch) {
        (1, 2) => {
            for &s in &samples[..frames] {
                dst.push(s);
                dst.push(s);
            }
            Ok(())
        }
        (2, 1) => {
            for frame in samples[..frames * 2].as_chunks::<2>().0 {
                dst.push(0.5 * (frame[0] + frame[1]));
            }
            Ok(())
        }
        (6 | 8, 2) => downmix_to_stereo(samples, in_ch, dst),
        (6 | 8, 1) => {
            let mut stereo = Vec::new();
            downmix_to_stereo(samples, in_ch, &mut stereo)?;
            for frame in stereo.as_chunks::<2>().0 {
                dst.push(0.5 * (frame[0] + frame[1]));
            }
            Ok(())
        }
        _ => Err(PcmError::InvalidChannels(out_ch)),
    }
}

/// Nombre de canaux traités par `rubato` après downmix BS.775 éventuel (1 pour mono, 2 pour stéréo/5.1/7.1).
fn resampler_channels(input_channels: u8) -> u8 {
    if input_channels > 2 { 2 } else { input_channels }
}

/// Vitesse en pour cent en millièmes, comme l'attend [`TimeStretch`].
fn permille(percent: i32) -> u16 {
    u16::try_from(percent.clamp(25, 400) * 10).unwrap_or(1000)
}

/// Étire le bloc (1 ou 2 canaux, déjà validé) à la vitesse voulue, puis le rééchantillonne pour la sortie. À 1x
/// l'étirement rend les échantillons au bit près.
fn stretch_then_resample(
    block: ValidatedPcmBlock<'_>,
    rate_percent: i32,
    stretch: &mut Option<TimeStretch>,
    stretch_format: &mut Option<(u32, u8)>,
    stretched: &mut Vec<f32>,
    resampler: &mut PcmResampler,
) -> Result<Vec<f32>, ErrorKind> {
    let format = block.format();
    let wanted = (format.sample_rate(), format.channels());
    if *stretch_format != Some(wanted) {
        let mut new = TimeStretch::new(wanted.0, wanted.1).map_err(|_| ErrorKind::AudioStopped)?;
        new.set_rate_permille(permille(rate_percent));
        (*stretch, *stretch_format) = (Some(new), Some(wanted));
    }
    let Some(stretch) = stretch else { return Err(ErrorKind::AudioStopped) };
    stretched.clear();
    stretch.process(block.samples(), stretched).map_err(|_| ErrorKind::AudioStopped)?;
    let stretched = ValidatedPcmBlock::validate(format, stretched).map_err(|_| ErrorKind::AudioStopped)?;
    resampler.process_validated(stretched).map_err(|_| ErrorKind::AudioStopped)
}

/// Crête maximale laissée au volume : +6 dB, pour garder intactes les crêtes légères des MP3 et AAC. La file de sortie
/// n'écrête à 1,0 qu'après le volume : sans cette borne, une trame abîmée (22 fois le maximum) ressort à plein niveau
/// même à 10 %. Sans effet une fois le limiteur engagé, qui tient un plafond plus bas ; utile pendant sa rampe.
const MAX_PEAK_BEFORE_VOLUME: f32 = 2.0;

fn bound_peaks(samples: &mut [f32]) {
    for sample in samples {
        *sample = sample.clamp(-MAX_PEAK_BEFORE_VOLUME, MAX_PEAK_BEFORE_VOLUME);
    }
}

/// Applique le volume (0 à 100 pour cent) aux échantillons PCM déjà adaptés au format de sortie (2.13).
fn apply_gain(samples: &mut [f32], volume_percent: i32) {
    let gain = volume_percent.clamp(0, 100) as f32 / 100.0;
    if gain != 1.0 {
        for sample in samples {
            *sample *= gain;
        }
    }
}

/// Interface du processus fils audio, mockable pour les tests unitaires du moteur.
///
/// Contrat : `open`, `seek` et `send` ne doivent jamais attendre, car ils sont appelés sous barrière.
/// L'attente de fin OS du fils reste dans `stop` / `Drop` sur le fil pilote, hors barrière.
pub trait AudioPeer {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent>;
    /// Ne jamais attendre, appelé sous barrière.
    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError>;
    /// Ouvre directement la piste `track_id` du conteneur (`OpenAudio`) ; par défaut, la piste par défaut.
    /// Ne jamais attendre, appelé sous barrière.
    fn open_audio(&mut self, file: &File, epoch: u32, start_us: i64, _track_id: u32) -> Result<(), SendError> {
        self.open(file, epoch, start_us)
    }
    /// Ne jamais attendre, appelé sous barrière.
    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError>;
    /// Ne jamais attendre, appelé sous barrière.
    fn send(&mut self, message: Message) -> Result<(), SendError>;
    fn stop(&mut self);
    /// Code de sortie du fils, s'il s'est arrêté.
    fn exit_code(&self) -> Option<u32> {
        None
    }
}

#[cfg(windows)]
impl AudioPeer for Child {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
        Child::next_event(self, wait)
    }

    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        Child::open_nowait(self, file, epoch, start_us)
    }

    fn open_audio(&mut self, file: &File, epoch: u32, start_us: i64, track_id: u32) -> Result<(), SendError> {
        Child::open_audio_nowait(self, file, epoch, start_us, track_id)
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        Child::seek_nowait(self, epoch, mode, target_us)
    }

    fn send(&mut self, message: Message) -> Result<(), SendError> {
        Child::send_nowait(self, message)
    }

    fn stop(&mut self) {
        Child::stop(self);
    }

    fn exit_code(&self) -> Option<u32> {
        Child::exit_code(self)
    }
}

/// Les envois vont dans un tube local vidé par le fils ; seul le fil pilote du son peut y attendre, jamais la vidéo.
#[cfg(target_os = "macos")]
impl AudioPeer for Child {
    fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
        Child::next_event(self, wait)
    }

    fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
        Child::open(self, file, epoch, start_us)
    }

    fn open_audio(&mut self, file: &File, epoch: u32, start_us: i64, track_id: u32) -> Result<(), SendError> {
        Child::open_audio(self, file, epoch, start_us, track_id)
    }

    fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
        Child::seek(self, epoch, mode, target_us)
    }

    fn send(&mut self, message: Message) -> Result<(), SendError> {
        Child::send(self, message)
    }

    fn stop(&mut self) {
        Child::stop(self);
    }
}

/// Source de blocs PCM validés (tampon circulaire partagé réel ou doublure de test).
pub trait AudioRing {
    fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError>;
    fn read_block<'a>(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &'a mut Vec<f32>,
    ) -> Result<ValidatedPcmBlock<'a>, RingError>;
    fn reset_pts(&mut self);
}

impl AudioRing for PcmRingReader {
    fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError> {
        PcmRingReader::accept_init(self, ring, expected_handle)
    }

    fn read_block<'a>(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &'a mut Vec<f32>,
    ) -> Result<ValidatedPcmBlock<'a>, RingError> {
        PcmRingReader::read_validated_block(self, offset_bytes, frames, pts_us, out)
    }

    fn reset_pts(&mut self) {
        PcmRingReader::reset_pts(self);
    }
}

/// Sortie audio côté principal (WASAPI réel ou doublure de test).
pub trait AudioOutput {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u8;
    fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError>;
    fn play(&mut self) -> Result<(), AudioOutputError>;
    fn pause(&mut self) -> Result<(), AudioOutputError>;
    fn clear(&mut self);
    fn stop(&mut self);
    fn is_device_lost(&self) -> bool;
    fn check_and_recover(&mut self) -> Result<bool, AudioOutputError>;
    fn frames_played(&self) -> u64 {
        0
    }

    /// Latence estimée entre l'appel au rappel de sortie et la lecture effective (0 si inconnue).
    fn latency_us(&self) -> u64 {
        0
    }

    /// Instantané atomique `(trames jouées, latence)` issu du même rappel de sortie.
    fn clock_snapshot(&self) -> (u64, u64) {
        (self.frames_played(), self.latency_us())
    }

    /// Échantillons encore en attente dans la sortie (0 si non exposé).
    fn queued_samples(&self) -> usize {
        0
    }
}

impl AudioOutput for WasapiOutput {
    fn sample_rate(&self) -> u32 {
        WasapiOutput::sample_rate(self)
    }

    fn channels(&self) -> u8 {
        WasapiOutput::channels(self) as u8
    }

    fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
        WasapiOutput::push_interleaved(self, samples)
    }

    fn play(&mut self) -> Result<(), AudioOutputError> {
        WasapiOutput::play(self)
    }

    fn pause(&mut self) -> Result<(), AudioOutputError> {
        WasapiOutput::pause(self)
    }

    fn clear(&mut self) {
        WasapiOutput::clear(self);
    }

    fn stop(&mut self) {
        WasapiOutput::stop(self);
    }

    fn is_device_lost(&self) -> bool {
        WasapiOutput::is_device_lost(self)
    }

    fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
        WasapiOutput::check_and_recover(self)
    }

    fn frames_played(&self) -> u64 {
        WasapiOutput::frames_played(self)
    }

    fn latency_us(&self) -> u64 {
        WasapiOutput::latency_us(self)
    }

    fn clock_snapshot(&self) -> (u64, u64) {
        WasapiOutput::clock_snapshot(self)
    }

    fn queued_samples(&self) -> usize {
        WasapiOutput::queued_samples(self)
    }
}

type OpenOutputFn<O> = Box<dyn FnMut() -> Result<O, AudioOutputError> + Send>;

/// Fermeture de démarrage du fils audio réel (`utsushi-audio.exe` + anneau PCM), utilisée par le crochet de test.
#[cfg(feature = "test-hooks")]
pub type RealAudioStarter = Box<dyn FnOnce() -> Result<(Child, PcmRingReader, u64), ErrorKind> + Send>;

/// État d'ouverture de la sortie audio (WASAPI) sur le pipeline (crochet d'observation de test).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioOutputState {
    /// Ouverture de la sortie audio pas encore tentée.
    Pending = 0,
    /// Sortie audio (WASAPI) ouverte et active.
    Active = 1,
    /// Aucun périphérique de sortie audio disponible ou ouverture échouée.
    Unavailable = 2,
}

impl AudioOutputState {
    pub fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Active,
            2 => Self::Unavailable,
            _ => Self::Pending,
        }
    }
}

/// Pipeline audio complet attaché à une lecture vidéo (`Play`).
///
/// Son `Drop` arrête systématiquement la sortie WASAPI et le fils `utsushi-audio.exe`
/// (aucun processus orphelin, aucune fuite de poignée).
pub struct AudioPipeline<A: AudioPeer = Child, R: AudioRing = PcmRingReader, O: AudioOutput = WasapiOutput> {
    child: A,
    ring: R,
    expected_handle: u64,
    output: Option<O>,
    open_output: OpenOutputFn<O>,
    stop_gate: Arc<StopGate>,
    resampler: Option<PcmResampler>,
    input_format: Option<PcmFormat>,
    /// Époque propre au fils audio : reste strictement croissante même si le décodeur vidéo est recyclé.
    epoch: u32,
    open_start_us: i64,
    /// Piste du conteneur à ouvrir (`OpenAudio`) ; `None` : piste par défaut (`Open`).
    track_id: Option<u32>,
    /// Dernier `AudioRingInit` accepté : base du nouveau format après une bascule de piste (M.1).
    ring_init: Option<AudioRingInit>,
    /// Piste demandée par `SelectAudioTrack`, en attente de `AudioTrackReply`.
    pending_select: Option<u32>,
    /// Image montrée à la demande de bascule ; oubliée par un saut, qui place lui-même la piste.
    switch_shown_us: Option<i64>,
    /// Issue de la dernière sélection de piste, reprise par `take_track_result`.
    track_result: Option<Result<u32, ErrorKind>>,
    ring_ready: bool,
    paused: bool,
    eos: bool,
    pending_seek: Option<i64>,
    seek_gate: SeekGate,
    pending_release: Option<(u32, u32)>,
    pending_pcm: Vec<f32>,
    pending_pos: usize,
    scratch: Vec<f32>,
    downmix_scratch: Vec<f32>,
    adapt_scratch: Vec<f32>,
    limiter_flush_scratch: Vec<f32>,
    /// Réglages de traitement temps réel (Voix claires, Mode nuit) et étages DSP pré-alloués.
    processing: AudioProcessing,
    downmixer: Option<Downmixer>,
    night: Option<NightCompressor>,
    equalizer: Option<Equalizer>,
    limiter: Option<TruePeakLimiter>,
    limiter_engaged: bool,
    /// Gain constant du fichier (#7), sans effet tant qu'aucune mesure ne lui donne de cible.
    normalization: NormalizationGain,
    blocks_received: u64,
    received_end_us: Option<i64>,
    output_state: AudioOutputState,
    /// Volume courant en pour cent, borné à [0, 100] ; conservé après un saut ou une pause (2.13).
    volume: i32,
    /// Vitesse du son en pour cent, et son étirement, refait quand le format change (S.8).
    rate_percent: i32,
    stretch: Option<TimeStretch>,
    stretch_format: Option<(u32, u8)>,
    stretched: Vec<f32>,
    /// Ancre de l'horloge audio maître : position média du premier échantillon poussé et compteur de sortie associé.
    clock_anchor: Option<AudioClockAnchor>,
    /// Position média du premier échantillon du bloc en attente de poussée vers la sortie.
    pending_clock_pts: Option<i64>,
    /// PTS du premier échantillon d'entrée encore retenu dans le rééchantillonneur.
    resampler_first_pts: Option<i64>,
    /// Dernière génération de seek appliquée au pipeline (relie l'horloge partagée à sa cible).
    clock_generation: u64,
    /// Dernière position publiée de l'époque courante : l'horloge ne recule jamais pendant une lecture.
    last_clock_position_us: Cell<Option<i64>>,
    /// Fin estimée du dernier tampon du pilote (latence de sortie) pour `clock_finished`.
    finish_deadline: Cell<Option<Instant>>,
    /// Panne différée constatée hors de `poll` (échec de `play()` à la reprise).
    fault: Option<ErrorKind>,
    recovery_started_at: Option<Instant>,
    recovery_retry_after: Option<Instant>,
}

#[derive(Clone, Copy, Debug)]
struct AudioClockAnchor {
    base_frames: u64,
    base_pts_us: i64,
    sample_rate: u32,
    delay_frames: u64,
    /// Vitesse du son entendu depuis ce repère : une trame de sortie vaut `rate_percent` / 100 trame de film.
    rate_percent: i32,
}

impl AudioClockAnchor {
    fn position_us(&self, frames_played: u64, latency_us: u64) -> i64 {
        let elapsed = i128::from(frames_played.saturating_sub(self.base_frames));
        let latency_frames =
            i128::from(sanitize_output_latency_us(latency_us)) * i128::from(self.sample_rate) / 1_000_000;
        let advance = elapsed - i128::from(self.delay_frames) - latency_frames;
        let media_us = advance * 1_000_000 / i128::from(self.sample_rate) * i128::from(self.rate_percent) / 100;
        let position = i128::from(self.base_pts_us) + media_us;
        position.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }
}

/// Une latence annoncée au-delà de la borne plausible (1 s) est une valeur de pilote fausse : ignorée.
fn sanitize_output_latency_us(latency_us: u64) -> u64 {
    if latency_us <= MAX_OUTPUT_LATENCY_US { latency_us } else { 0 }
}

/// Lance le fils audio confiné et lui remet le tampon PCM ; rend aussi la valeur que le fils doit annoncer.
#[cfg(windows)]
fn spawn_audio_child(
    supervisor: &Supervisor,
    spec: &ChildSpec,
    ring: &PcmRingReader,
    timeouts: Timeouts,
) -> Result<(Child, u64), SpawnError> {
    supervisor.spawn_with_section(spec, Peer::Audio, ring.section_handle(), ring.capacity_bytes(), timeouts)
}

#[cfg(target_os = "macos")]
fn spawn_audio_child(
    launcher: &Supervisor,
    spec: &ChildSpec,
    ring: &PcmRingReader,
    timeouts: Timeouts,
) -> Result<(Child, u64), SpawnError> {
    launcher.supervise_audio(spec, ring.section_handle(), timeouts)
}

impl AudioPipeline<Child, PcmRingReader, WasapiOutput> {
    /// Crée la section PCM anonyme et lance `utsushi-audio.exe` confiné en AppContainer `utsushi.audio`.
    pub fn spawn(
        supervisor: &Supervisor,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        start_us: i64,
        paused: bool,
    ) -> Result<Self, ErrorKind> {
        let ring = PcmRingReader::create(AUDIO_RING_CAPACITY_BYTES).map_err(|_| ErrorKind::AudioStopped)?;
        let spec = audio_child_spec(audio_exe);
        let (child, expected_handle) =
            spawn_audio_child(supervisor, &spec, &ring, timeouts).map_err(|e| audio_spawn_error_kind(&e))?;
        Ok(Self::from_parts(child, ring, expected_handle, WasapiOutput::open_default, start_us, paused))
    }
}

impl<A: AudioPeer, R: AudioRing, O: AudioOutput> AudioPipeline<A, R, O> {
    pub fn from_parts(
        child: A,
        ring: R,
        expected_handle: u64,
        open_output: fn() -> Result<O, AudioOutputError>,
        start_us: i64,
        paused: bool,
    ) -> Self
    where
        O: 'static,
    {
        Self::from_parts_with_stop(
            child,
            ring,
            expected_handle,
            Box::new(open_output),
            start_us,
            paused,
            Arc::new(StopGate::new()),
            100,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts_with_stop(
        child: A,
        ring: R,
        expected_handle: u64,
        open_output: OpenOutputFn<O>,
        start_us: i64,
        paused: bool,
        stop_gate: Arc<StopGate>,
        initial_volume: i32,
    ) -> Self {
        Self {
            child,
            ring,
            expected_handle,
            output: None,
            open_output,
            stop_gate,
            resampler: None,
            input_format: None,
            epoch: 1,
            open_start_us: start_us.max(0),
            track_id: None,
            ring_init: None,
            pending_select: None,
            switch_shown_us: None,
            track_result: None,
            ring_ready: false,
            paused,
            eos: false,
            pending_seek: None,
            seek_gate: SeekGate::new(),
            pending_release: None,
            pending_pcm: Vec::new(),
            pending_pos: 0,
            scratch: Vec::new(),
            downmix_scratch: Vec::new(),
            adapt_scratch: Vec::new(),
            limiter_flush_scratch: Vec::new(),
            processing: AudioProcessing::default(),
            downmixer: None,
            night: None,
            equalizer: None,
            limiter: None,
            limiter_engaged: false,
            normalization: NormalizationGain::default(),
            blocks_received: 0,
            received_end_us: None,
            output_state: AudioOutputState::Pending,
            volume: initial_volume.clamp(0, 100),
            rate_percent: 100,
            stretch: None,
            stretch_format: None,
            stretched: Vec::new(),
            clock_anchor: None,
            pending_clock_pts: None,
            resampler_first_pts: None,
            clock_generation: 0,
            last_clock_position_us: Cell::new(None),
            finish_deadline: Cell::new(None),
            fault: None,
            recovery_started_at: None,
            recovery_retry_after: None,
        }
    }

    /// Fixe la piste du conteneur ouverte au `Hello` (avant le premier `poll`).
    pub fn with_track(mut self, track_id: Option<u32>) -> Self {
        self.track_id = track_id;
        self
    }

    pub fn blocks_received(&self) -> u64 {
        self.blocks_received
    }

    /// Nombre de canaux d'entrée du flux décodé (0 tant que le format n'est pas connu).
    pub fn input_channels(&self) -> u8 {
        self.input_format.map_or(0, PcmFormat::channels)
    }

    pub fn has_output(&self) -> bool {
        self.output.is_some()
    }

    pub fn output_state(&self) -> AudioOutputState {
        self.output_state
    }

    pub fn output_frames_played(&self) -> u64 {
        self.output.as_ref().map_or(0, AudioOutput::frames_played)
    }

    /// Position média courante d'après les échantillons PCM réellement consommés par la sortie, corrigée
    /// de la latence de sortie et du délai du rééchantillonneur ; `None` tant que l'horloge n'est pas ancrée.
    pub fn clock_position_us(&self) -> Option<i64> {
        if self.stop_gate.is_stopped() || self.output_state != AudioOutputState::Active {
            return None;
        }
        let output = self.output.as_ref()?;
        if output.is_device_lost() {
            return None;
        }
        let anchor = self.clock_anchor?;
        if anchor.sample_rate == 0 {
            return None;
        }
        let (frames_played, latency_us) = output.clock_snapshot();
        let candidate = anchor.position_us(frames_played, latency_us);
        let position = self.last_clock_position_us.get().map_or(candidate, |last| last.max(candidate));
        self.last_clock_position_us.set(Some(position));
        Some(position)
    }

    /// Vrai lorsque la piste a atteint sa fin et que la sortie a consommé tous les échantillons poussés.
    ///
    /// La fin du dernier tampon matériel est estimée depuis la file vide et la latence annoncée par le pilote,
    /// pas mesurée dans le tampon WASAPI ; une latence fausse au-delà de [`MAX_OUTPUT_LATENCY_US`] est ignorée
    /// et la borne d'attente est limitée à [`MAX_OUTPUT_LATENCY_US`].
    pub fn clock_finished(&self) -> bool {
        if !(self.eos && self.clock_anchor.is_some() && self.pending_release.is_none() && self.pending_pcm.is_empty()) {
            return false;
        }
        let Some(output) = self.output.as_ref() else { return false };
        if output.is_device_lost() || output.queued_samples() != 0 {
            self.finish_deadline.set(None);
            return false;
        }
        let now = Instant::now();
        let deadline = match self.finish_deadline.get() {
            Some(deadline) => deadline,
            None => {
                let latency = Duration::from_micros(sanitize_output_latency_us(output.clock_snapshot().1));
                let deadline = now.checked_add(latency).unwrap_or(now);
                self.finish_deadline.set(Some(deadline));
                deadline
            }
        };
        now >= deadline
    }

    fn reset_clock(&mut self) {
        self.clock_anchor = None;
        self.pending_clock_pts = None;
        self.resampler_first_pts = None;
        if let Some(stretch) = &mut self.stretch {
            stretch.reset();
        }
        if let Some(downmixer) = &mut self.downmixer {
            downmixer.reset_ramp();
        }
        if let Some(night) = &mut self.night {
            night.reset();
        }
        if let Some(equalizer) = &mut self.equalizer {
            equalizer.reset();
        }
        if let Some(limiter) = &mut self.limiter {
            limiter.reset();
        }
        self.limiter_engaged = false;
        self.last_clock_position_us.set(None);
        self.finish_deadline.set(None);
    }

    fn clock_generation(&self) -> u64 {
        self.clock_generation
    }

    fn set_clock_generation(&mut self, generation: u64) {
        self.clock_generation = generation;
    }

    pub fn is_eos(&self) -> bool {
        self.eos
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Change la vitesse, en pour cent, bornée à 25 - 400 : les blocs suivants sont étirés à hauteur constante (S.8).
    /// L'appelant saute ensuite, pour que rien d'ancien ne reste dans la sortie.
    pub fn set_rate(&mut self, percent: i32) {
        self.rate_percent = percent.clamp(25, 400);
        if let Some(stretch) = &mut self.stretch {
            stretch.set_rate_permille(permille(self.rate_percent));
        }
        if let Some(downmixer) = &mut self.downmixer {
            downmixer.reset_ramp();
        }
        if let Some(night) = &mut self.night {
            night.reset();
        }
        if let Some(equalizer) = &mut self.equalizer {
            equalizer.reset();
        }
        if let Some(limiter) = &mut self.limiter {
            limiter.reset();
        }
        self.limiter_engaged = false;
    }

    /// Règle le volume, borné à [0, 100] pour cent : les blocs PCM suivants sont mis à l'échelle (2.13).
    pub fn set_volume(&mut self, percent: i32) {
        self.volume = percent.clamp(0, 100);
    }

    /// Règle le gain de normalisation, borné par l'étage : immédiat avant le premier son, par rampe ensuite.
    pub fn set_normalization_gain_db(&mut self, gain_db: f32) {
        self.normalization.set_target_db(gain_db);
    }

    /// Remet le gain de normalisation à 0 dB immédiat (changement de piste).
    pub fn reset_normalization(&mut self) {
        self.normalization = NormalizationGain::default();
    }

    /// Met à jour les réglages Voix claires, Mode nuit et égaliseur à la volée sans claquement ni allocation.
    pub fn set_processing(&mut self, processing: AudioProcessing) {
        self.processing = processing;
        if let (Some(downmixer), Some(fmt)) = (&mut self.downmixer, self.input_format) {
            downmixer.set_center_boost_db_ramped(processing.effective_center_boost_db(), fmt.sample_rate());
        }
        if let Some(night) = &mut self.night {
            night.set_enabled(processing.night_mode);
            night.set_strength(processing.night_strength);
        }
        if let Some(equalizer) = &mut self.equalizer {
            equalizer.set_gains(processing.equalizer_db.map(f32::from));
        }
    }

    /// Configure les étages DSP pré-alloués (`Equalizer`, `NightCompressor` et `TruePeakLimiter`) pour le format de sortie.
    fn configure_output_dsp(&mut self, sample_rate: u32, channels: u8) -> Result<(), ErrorKind> {
        let mut night = NightCompressor::new(sample_rate, channels).map_err(|_| ErrorKind::AudioStopped)?;
        night.set_enabled(self.processing.night_mode);
        night.set_strength(self.processing.night_strength);
        let mut equalizer = Equalizer::new(sample_rate, channels).map_err(|_| ErrorKind::AudioStopped)?;
        if let Some(input) = self.input_format {
            equalizer.set_source_rate(input.sample_rate());
        }
        equalizer.set_gains(self.processing.equalizer_db.map(f32::from));
        let limiter = TruePeakLimiter::new(sample_rate, channels).map_err(|_| ErrorKind::AudioStopped)?;
        let flush_samples = limiter.latency_frames().saturating_mul(usize::from(channels));
        if self.limiter_flush_scratch.capacity() < flush_samples {
            self.limiter_flush_scratch.reserve(flush_samples.saturating_sub(self.limiter_flush_scratch.len()));
        }
        self.night = Some(night);
        self.equalizer = Some(equalizer);
        self.limiter = Some(limiter);
        self.limiter_engaged = false;
        Ok(())
    }

    /// Adapte les étages au format d'entrée : downmixer pré-alloué pour un format multicanal (6 ou 8 canaux), ou le libère en mono/stéréo.
    fn configure_input_downmixer(&mut self, channels: u8) -> Result<(), ErrorKind> {
        // Une bande trop haute pour la piste elle-même est ignorée, quelle que soit la sortie, déjà ouverte ou non.
        if let (Some(equalizer), Some(input)) = (&mut self.equalizer, self.input_format) {
            equalizer.set_source_rate(input.sample_rate());
        }
        if channels > 2 {
            let dm = Downmixer::with_center_boost_db(channels, self.processing.effective_center_boost_db())
                .map_err(|_| ErrorKind::AudioStopped)?;
            self.downmixer = Some(dm);
        } else {
            self.downmixer = None;
        }
        Ok(())
    }

    /// Synchronise l'état pause/reprise de la sortie audio.
    pub fn set_paused(&mut self, paused: bool) {
        if self.stop_gate.is_stopped() {
            return;
        }
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if let Some(output) = &mut self.output {
            if paused {
                let _ = output.pause();
            } else {
                if self.stop_gate.is_stopped() {
                    output.stop();
                    self.output = None;
                    self.resampler = None;
                    self.reset_clock();
                    return;
                }
                let play_failed = output.play().is_err();
                if play_failed || self.stop_gate.is_stopped() {
                    if self.stop_gate.is_stopped() {
                        output.stop();
                    }
                    self.output = None;
                    self.resampler = None;
                    self.output_state = AudioOutputState::Unavailable;
                    self.reset_clock();
                    if play_failed {
                        self.fault = Some(ErrorKind::AudioStopped);
                    }
                }
            }
        }
    }

    /// Synchronise un saut vidéo vers le fils audio (vide la sortie et réinitialise le rééchantillonneur).
    pub fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        if self.stop_gate.is_stopped() {
            return Ok(());
        }
        let target = target_us.max(0);
        self.received_end_us = None;
        self.pending_pcm.clear();
        self.pending_pos = 0;
        self.pending_release = None;
        self.reset_clock();
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        if let Some(output) = &mut self.output {
            output.clear();
        }
        self.ring.reset_pts();
        self.eos = false;
        self.switch_shown_us = None;

        if !self.ring_ready {
            self.pending_seek = Some(target);
            return Ok(());
        }
        if let Some(target_us) = self.seek_gate.request(target) {
            self.send_seek(target_us)?;
        }
        Ok(())
    }

    fn send_seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        if self.stop_gate.is_stopped() {
            return Ok(());
        }
        let next_epoch = self.epoch.wrapping_add(1);
        self.epoch = next_epoch;
        self.child.seek(next_epoch, SeekMode::Precise, target_us).map_err(|e| audio_send_error_kind(&e))?;
        #[cfg(feature = "test-hooks")]
        {
            let mut guard = AUDIO_BLOCK_TELEMETRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.last_seek_epoch = next_epoch;
            guard.last_seek_target_us = target_us;
        }
        Ok(())
    }

    /// Fait avancer le dialogue avec le fils audio et l'alimentation de la sortie, sans bloquer plus de [`REFILL_WAIT`].
    pub fn poll(&mut self, file: &File) -> Result<(), ErrorKind> {
        if self.stop_gate.is_stopped() {
            return Ok(());
        }
        if let Some(kind) = self.fault.take() {
            return Err(kind);
        }
        if self.output.as_ref().is_some_and(AudioOutput::is_device_lost) {
            if self.stop_gate.is_stopped() {
                if let Some(mut output) = self.output.take() {
                    output.stop();
                }
                self.output_state = AudioOutputState::Unavailable;
                self.resampler = None;
                self.reset_clock();
                return Ok(());
            }
            let now = Instant::now();
            if self.recovery_retry_after.is_some_and(|at| now < at) {
                return Ok(());
            }
            self.recovery_retry_after = Some(now + RECOVERY_RETRY_INTERVAL);
            if self.recovery_started_at.is_none() {
                self.recovery_started_at = Some(now);
            }
            let recovery = self.output.as_mut().expect("sortie présente").check_and_recover();
            match recovery {
                Ok(true) => {
                    if self.stop_gate.is_stopped() {
                        if let Some(mut output) = self.output.take() {
                            output.stop();
                        }
                        self.output_state = AudioOutputState::Unavailable;
                        self.resampler = None;
                        self.reset_clock();
                        return Ok(());
                    }
                    self.recovery_started_at = None;
                    self.recovery_retry_after = None;
                    let pending = self.pending_release.take();
                    self.pending_pcm.clear();
                    self.pending_pos = 0;
                    self.pending_clock_pts = None;
                    self.resampler_first_pts = None;
                    if let Some((offset_bytes, frames)) = pending {
                        self.release_block(offset_bytes, frames)?;
                    }
                    if let Some(output) = self.output.as_mut() {
                        output.clear();
                    }
                    let output_rate = self.output.as_ref().map_or(0, AudioOutput::sample_rate);
                    let output_ch = self.output.as_ref().map_or(0, AudioOutput::channels);
                    if let Some(fmt) = self.input_format {
                        let resampler =
                            PcmResampler::new(fmt.sample_rate(), output_rate, resampler_channels(fmt.channels()))
                                .map_err(|_| ErrorKind::AudioStopped)?;
                        self.resampler = Some(resampler);
                    }
                    if output_rate > 0 && output_ch > 0 {
                        self.configure_output_dsp(output_rate, output_ch)?;
                    }
                    self.reset_clock();
                }
                Ok(false) => {
                    if self.stop_gate.is_stopped() {
                        if let Some(mut output) = self.output.take() {
                            output.stop();
                        }
                        self.output_state = AudioOutputState::Unavailable;
                        self.resampler = None;
                        self.reset_clock();
                        return Ok(());
                    }
                    return Ok(());
                }
                Err(_) => {
                    let started = self.recovery_started_at.unwrap_or(now);
                    if now.saturating_duration_since(started) >= RECOVERY_TIMEOUT {
                        if let Some(mut output) = self.output.take() {
                            output.stop();
                        }
                        self.output_state = AudioOutputState::Unavailable;
                        self.resampler = None;
                        self.reset_clock();
                        return Err(ErrorKind::AudioStopped);
                    }
                    return Ok(());
                }
            }
        }

        if self.stop_gate.is_stopped() {
            return Ok(());
        }

        if !self.paused {
            self.flush_pending()?;
        }

        let refill_until = Instant::now() + REFILL_WAIT;
        let mut wait = Duration::ZERO;
        for _ in 0..MAX_AUDIO_EVENTS_PER_POLL {
            if self.stop_gate.is_stopped() {
                return Ok(());
            }
            let Some(event) = self.child.next_event(std::mem::take(&mut wait)) else {
                break;
            };
            match event {
                ChildEvent::Message(Message::Hello { .. }) => {
                    if self.stop_gate.is_stopped() {
                        return Ok(());
                    }
                    let epoch = self.epoch;
                    let start_us = self.open_start_us;
                    match self.track_id {
                        Some(track_id) => self.child.open_audio(file, epoch, start_us, track_id),
                        None => self.child.open(file, epoch, start_us),
                    }
                    .map_err(|e| audio_send_error_kind(&e))?;
                }
                ChildEvent::Message(Message::AudioRingInit(init)) => {
                    self.on_ring_init(&init)?;
                }
                ChildEvent::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us }) => {
                    if epoch != self.epoch {
                        continue;
                    }
                    if self.pending_release.is_some() {
                        return Err(ErrorKind::AudioStopped);
                    }
                    if let Some(target_us) = self.seek_gate.completed() {
                        self.send_seek(target_us)?;
                        continue;
                    }
                    self.on_block_ready(offset_bytes, frames, pts_us)?;
                    if self.pending_release.is_none() {
                        wait = refill_until.saturating_duration_since(Instant::now());
                    }
                }
                ChildEvent::Message(Message::Eos { epoch }) => {
                    if epoch == self.epoch {
                        if let Some(target_us) = self.seek_gate.completed() {
                            self.send_seek(target_us)?;
                        } else if !self.eos {
                            self.eos = true;
                            self.flush_limiter_on_eos()?;
                        }
                    }
                }
                ChildEvent::Message(Message::StatsReply { .. }) => {}
                ChildEvent::Message(Message::AudioTrackReply { epoch, track_id, code, sample_rate, channels }) => {
                    // La réponse peut venir d'avant un saut : le format du tampon a changé quand même.
                    if epoch <= self.epoch && self.pending_select == Some(track_id) {
                        self.pending_select = None;
                        self.track_result = Some(match code {
                            None => self.adopt_track_format(sample_rate, channels).map(|()| track_id),
                            Some(code) => Err(audio_track_refusal_kind(code)),
                        });
                    }
                }
                ChildEvent::Message(_) => return Err(ErrorKind::AudioStopped),
                ChildEvent::Failed(failure) => return Err(audio_error_kind(&failure)),
            }
        }
        Ok(())
    }

    fn on_ring_init(&mut self, init: &AudioRingInit) -> Result<(), ErrorKind> {
        let format = match self.ring.accept_init(init, self.expected_handle) {
            Ok(f) => f,
            Err(_) => {
                self.child.stop();
                return Err(ErrorKind::AudioStopped);
            }
        };
        if !is_supported_channel_count(format.channels()) {
            self.child.stop();
            return Err(ErrorKind::UnsupportedAudio);
        }
        self.input_format = Some(format);
        self.ring_init = Some(init.clone());
        self.ring_ready = true;
        self.configure_input_downmixer(format.channels())?;

        if self.output.is_none() && !self.stop_gate.is_stopped() {
            // Ouverture lente hors barrière : `Drop` ne bloque jamais sur WASAPI.
            // Une ouverture déjà en cours peut se terminer sur le pilote, mais elle est fermée sans jamais jouer.
            match (self.open_output)() {
                Ok(mut output) => {
                    if self.stop_gate.is_stopped() {
                        output.stop();
                        return Ok(());
                    }
                    // Downmix BS.775 exécuté avant `rubato` : le rééchantillonneur tourne en 1 ou 2 canaux.
                    let resampler = PcmResampler::new(
                        format.sample_rate(),
                        output.sample_rate(),
                        resampler_channels(format.channels()),
                    )
                    .map_err(|_| ErrorKind::AudioStopped)?;
                    if self.stop_gate.is_stopped() {
                        output.stop();
                        return Ok(());
                    }
                    if !self.paused {
                        if output.play().is_err() {
                            return Err(ErrorKind::AudioStopped);
                        }
                        if self.stop_gate.is_stopped() {
                            output.stop();
                            self.output = None;
                            return Ok(());
                        }
                    }
                    let output_rate = output.sample_rate();
                    let output_ch = output.channels();
                    self.resampler = Some(resampler);
                    self.output = Some(output);
                    self.output_state = AudioOutputState::Active;
                    self.configure_output_dsp(output_rate, output_ch)?;
                    self.reset_clock();
                }
                Err(AudioOutputError::DeviceUnavailable) => {
                    // Aucun périphérique de sortie audio disponible (ex. machine sans carte son) :
                    // on laisse le fils audio fonctionner sans crasher ni bloquer la vidéo.
                    self.output_state = AudioOutputState::Unavailable;
                }
                Err(_) => {
                    self.output_state = AudioOutputState::Unavailable;
                    return Err(ErrorKind::AudioStopped);
                }
            }
        }

        if let Some(target_us) = self.pending_seek.take().and_then(|t| self.seek_gate.request(t)) {
            self.send_seek(target_us)?;
        }
        Ok(())
    }

    /// Demande la bascule vers la piste `track_id` (M.1). Refusée tout de suite si le tampon n'est pas prêt ou si une
    /// bascule est déjà en cours ; sinon l'issue arrive avec `AudioTrackReply`.
    pub fn select_track(&mut self, track_id: u32) {
        if !self.ring_ready || self.pending_select.is_some() {
            self.track_result = Some(Err(ErrorKind::AudioStopped));
            return;
        }
        match self.child.send(Message::SelectAudioTrack { epoch: self.epoch, track_id }) {
            Ok(()) => (self.pending_select, self.switch_shown_us) = (Some(track_id), None),
            Err(_) => self.track_result = Some(Err(ErrorKind::AudioStopped)),
        }
    }

    /// Comme [`select_track`](Self::select_track), avec la position de l'image montrée : la piste reprend là si le son
    /// n'en donne plus (fini avant l'image, ou jamais entendu).
    pub fn select_track_at(&mut self, track_id: u32, shown_us: i64) {
        self.select_track(track_id);
        if self.pending_select == Some(track_id) {
            self.switch_shown_us = Some(shown_us);
        }
    }

    /// Voir [`AudioControl::decoder_stuck`].
    pub fn is_decoder_stuck(&self) -> bool {
        self.child.exit_code() == Some(utsushi_audio::EXIT_DECODER_STUCK)
    }

    /// Voir [`AudioControl::received_end_us`].
    pub fn received_end_us(&self) -> Option<i64> {
        self.received_end_us
    }

    /// Vrai quand le fils a tout lu : le tampon est prêt même si aucun bloc n'est venu.
    pub fn has_ended(&self) -> bool {
        self.ring_ready && self.eos
    }

    /// Issue de la dernière bascule demandée, une seule fois.
    pub fn take_track_result(&mut self) -> Option<Result<u32, ErrorKind>> {
        self.track_result.take()
    }

    /// Adopte le format de la nouvelle piste : le tampon est relu sous ce format (fréquence et canaux), les échantillons
    /// de l'ancienne piste encore en attente sont jetés et le rééchantillonneur est refait pour la sortie courante. Le son
    /// repart de la position entendue.
    fn adopt_track_format(&mut self, sample_rate: u32, channels: u8) -> Result<(), ErrorKind> {
        let Some(mut init) = self.ring_init.clone() else { return Err(ErrorKind::AudioStopped) };
        // Ce qu'on entend, lu avant de vider la sortie : le fils, lui, a décodé plus loin.
        let clock_us = self.clock_position_us();
        let heard_us = match self.switch_shown_us.take() {
            Some(shown_us) if clock_us.is_none() || self.clock_finished() => Some(shown_us),
            _ => clock_us,
        };
        (init.sample_rate, init.channels) = (sample_rate, channels);
        // Nouvelle piste : le premier son sort à 0 dB en attendant sa propre mesure (#7).
        self.normalization = NormalizationGain::default();
        let format = match self.ring.accept_init(&init, self.expected_handle) {
            Ok(format) => format,
            Err(_) => {
                self.child.stop();
                return Err(ErrorKind::AudioStopped);
            }
        };
        if !is_supported_channel_count(format.channels()) {
            self.child.stop();
            return Err(ErrorKind::UnsupportedAudio);
        }
        self.ring_init = Some(init);
        self.input_format = Some(format);
        self.configure_input_downmixer(format.channels())?;
        self.pending_pcm.clear();
        self.pending_pos = 0;
        // Le bloc de l'ancienne piste tenu (pause, sortie pleine) est rendu : le fils l'attend pour continuer.
        if let Some((offset_bytes, frames)) = self.pending_release.take() {
            self.release_block(offset_bytes, frames)?;
        }
        if let Some(output) = self.output.as_mut() {
            output.clear();
            self.resampler = Some(
                PcmResampler::new(format.sample_rate(), output.sample_rate(), resampler_channels(format.channels()))
                    .map_err(|_| ErrorKind::AudioStopped)?,
            );
        }
        match heard_us {
            Some(position_us) => self.seek(position_us),
            None => {
                self.reset_clock();
                self.eos = false;
                Ok(())
            }
        }
    }

    fn on_block_ready(&mut self, offset_bytes: u32, frames: u32, pts_us: i64) -> Result<(), ErrorKind> {
        self.finish_deadline.set(None);
        let block = match self.ring.read_block(offset_bytes, frames, pts_us, &mut self.scratch) {
            Ok(b) => b,
            Err(_) => {
                self.child.stop();
                return Err(ErrorKind::AudioStopped);
            }
        };
        self.blocks_received = self.blocks_received.saturating_add(1);
        let sample_rate = i64::from(block.format().sample_rate().max(1));
        self.received_end_us = Some(pts_us.saturating_add(i64::from(frames) * 1_000_000 / sample_rate));
        #[cfg(feature = "test-hooks")]
        {
            let mut guard = AUDIO_BLOCK_TELEMETRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.blocks_received = self.blocks_received;
            guard.last_block_epoch = self.epoch;
            guard.last_block_pts_us = pts_us;
        }

        if let (Some(output), Some(resampler)) = (&mut self.output, &mut self.resampler) {
            // Le premier échantillon étiré est le premier échantillon reçu : son heure vaut pour le repère.
            if self.resampler_first_pts.is_none() {
                self.resampler_first_pts = Some(pts_us);
            }
            let in_ch = block.format().channels();
            let (resampled, resampled_ch) = if in_ch > 2 {
                let downmixer = self.downmixer.as_mut().ok_or(ErrorKind::AudioStopped)?;
                if downmixer.process_interleaved_unclipped_mut(block.samples(), &mut self.downmix_scratch).is_err() {
                    self.child.stop();
                    return Err(ErrorKind::AudioStopped);
                }
                let stereo_fmt =
                    PcmFormat::new(block.format().sample_rate(), 2).map_err(|_| ErrorKind::AudioStopped)?;
                let stereo_block = ValidatedPcmBlock::validate(stereo_fmt, &self.downmix_scratch)
                    .map_err(|_| ErrorKind::AudioStopped)?;
                let resampled = stretch_then_resample(
                    stereo_block,
                    self.rate_percent,
                    &mut self.stretch,
                    &mut self.stretch_format,
                    &mut self.stretched,
                    resampler,
                )?;
                (resampled, 2u8)
            } else {
                let resampled = stretch_then_resample(
                    block,
                    self.rate_percent,
                    &mut self.stretch,
                    &mut self.stretch_format,
                    &mut self.stretched,
                    resampler,
                )?;
                (resampled, in_ch)
            };
            let out_ch = output.channels();
            if adapt_channels(&resampled, resampled_ch, out_ch, &mut self.adapt_scratch).is_err() {
                self.child.stop();
                return Err(ErrorKind::AudioStopped);
            }
            // Égaliseur, avant le Mode nuit : court-circuité bit-exact à plat.
            let equalizer_bypassed = if let Some(equalizer) = self.equalizer.as_mut() {
                if equalizer.process_in_place(&mut self.adapt_scratch).is_err() {
                    self.child.stop();
                    return Err(ErrorKind::AudioStopped);
                }
                equalizer.is_bypassed()
            } else {
                true
            };
            // Normalisation, avant le Mode nuit : ses seuils fixes agissent alors pareil d'un fichier à l'autre.
            self.normalization.process_in_place(&mut self.adapt_scratch, output.sample_rate(), out_ch);
            // Mode nuit (D) : court-circuité bit-exact quand inactif et rampe revenue à 1,0.
            let night_bypassed = if let Some(night) = self.night.as_mut() {
                if night.process_in_place(&mut self.adapt_scratch).is_err() {
                    self.child.stop();
                    return Err(ErrorKind::AudioStopped);
                }
                night.is_bypassed()
            } else {
                true
            };
            // Limiteur vraie crête -1,0 dBTP : actif en 5.1/7.1 (remplace soft_clip), quand Mode nuit agit, quand
            // l'égaliseur n'est pas plat ou quand la normalisation relève le son ; court-circuité bit-exact sinon.
            let need_limiter = in_ch > 2 || !night_bypassed || !equalizer_bypassed || self.normalization.may_boost();
            if let Some(limiter) = self.limiter.as_mut() {
                match (self.limiter_engaged, need_limiter) {
                    (false, false) => {
                        self.pending_pcm.clear();
                        self.pending_pcm.extend_from_slice(&self.adapt_scratch);
                    }
                    (false, true) => {
                        if self.clock_anchor.is_some() {
                            limiter.engage_from_bypass();
                        } else {
                            limiter.reset();
                        }
                        self.limiter_engaged = true;
                        if limiter.process_interleaved(&self.adapt_scratch, &mut self.pending_pcm).is_err() {
                            self.child.stop();
                            return Err(ErrorKind::AudioStopped);
                        }
                    }
                    (true, true) => {
                        if limiter.process_interleaved(&self.adapt_scratch, &mut self.pending_pcm).is_err() {
                            self.child.stop();
                            return Err(ErrorKind::AudioStopped);
                        }
                    }
                    (true, false) => {
                        limiter.flush_to_bypass(&mut self.limiter_flush_scratch);
                        self.pending_pcm.clear();
                        self.pending_pcm.extend_from_slice(&self.limiter_flush_scratch);
                        self.pending_pcm.extend_from_slice(&self.adapt_scratch);
                        self.limiter_engaged = false;
                    }
                }
            } else {
                self.pending_pcm.clear();
                self.pending_pcm.extend_from_slice(&self.adapt_scratch);
            }
            let block_clock_pts = if self.pending_pcm.is_empty() { None } else { self.resampler_first_pts.take() };
            bound_peaks(&mut self.pending_pcm);
            apply_gain(&mut self.pending_pcm, self.volume);
            self.pending_pos = 0;
            self.pending_clock_pts = block_clock_pts;
            self.pending_release = Some((offset_bytes, frames));
            if !self.paused {
                self.flush_pending()?;
            }
        } else if self.paused {
            self.pending_pcm.clear();
            self.pending_pos = 0;
            self.pending_clock_pts = None;
            self.pending_release = Some((offset_bytes, frames));
        } else {
            self.release_block(offset_bytes, frames)?;
        }
        Ok(())
    }

    /// Vidange les dernières trames retenues dans le limiteur à la réception de `Eos`.
    fn flush_limiter_on_eos(&mut self) -> Result<(), ErrorKind> {
        if !self.limiter_engaged {
            return Ok(());
        }
        self.limiter_engaged = false;
        let Some(limiter) = self.limiter.as_mut() else {
            return Ok(());
        };
        if !limiter.has_buffered_frames() {
            return Ok(());
        }
        limiter.flush_interleaved(&mut self.limiter_flush_scratch);
        if self.limiter_flush_scratch.is_empty() {
            return Ok(());
        }
        // Flux fini pendant la rampe d'engagement du limiteur.
        bound_peaks(&mut self.limiter_flush_scratch);
        apply_gain(&mut self.limiter_flush_scratch, self.volume);
        if self.pending_pos >= self.pending_pcm.len() {
            self.pending_pcm.clear();
            self.pending_pos = 0;
        }
        self.pending_pcm.extend_from_slice(&self.limiter_flush_scratch);
        if self.clock_anchor.is_none() && self.pending_clock_pts.is_none() {
            self.pending_clock_pts = self.resampler_first_pts.take();
        }
        if !self.paused {
            self.flush_pending()?;
        }
        Ok(())
    }

    fn flush_pending(&mut self) -> Result<(), ErrorKind> {
        if self.stop_gate.is_stopped() {
            return Ok(());
        }
        if self.pending_release.is_none() && self.pending_pos >= self.pending_pcm.len() {
            return Ok(());
        }
        if let Some(output) = &mut self.output {
            let mut pending_anchor = if self.clock_anchor.is_none() {
                self.pending_clock_pts.map(|base_pts_us| AudioClockAnchor {
                    base_frames: output.clock_snapshot().0,
                    base_pts_us,
                    sample_rate: output.sample_rate(),
                    delay_frames: self.resampler.as_ref().map_or(0, |r| r.output_delay_frames() as u64),
                    rate_percent: self.rate_percent,
                })
            } else {
                None
            };
            while self.pending_pos < self.pending_pcm.len() {
                if self.stop_gate.is_stopped() {
                    return Ok(());
                }
                let remaining = &self.pending_pcm[self.pending_pos..];
                let pushed = output.push_interleaved(remaining).map_err(|_| ErrorKind::AudioStopped)?;
                if pushed == 0 {
                    // Tampon WASAPI plein : on reprendra au prochain tour du moteur (contre-pression).
                    return Ok(());
                }
                if let Some(anchor) = pending_anchor.take() {
                    self.clock_anchor = Some(anchor);
                    self.pending_clock_pts = None;
                    self.last_clock_position_us.set(None);
                }
                self.pending_pos += pushed;
            }
        }
        self.pending_pcm.clear();
        self.pending_pos = 0;
        self.pending_clock_pts = None;
        if let Some((offset_bytes, frames)) = self.pending_release.take() {
            self.release_block(offset_bytes, frames)?;
        }
        Ok(())
    }

    fn release_block(&mut self, offset_bytes: u32, frames: u32) -> Result<(), ErrorKind> {
        if self.stop_gate.is_stopped() {
            return Ok(());
        }
        let epoch = self.epoch;
        self.child
            .send(Message::AudioBlockRelease { epoch, offset_bytes, frames })
            .map_err(|e| audio_send_error_kind(&e))
    }
}

impl<A: AudioPeer, R: AudioRing, O: AudioOutput> AudioControl for AudioPipeline<A, R, O> {
    fn set_rate(&mut self, percent: i32) {
        AudioPipeline::set_rate(self, percent);
    }

    fn rate_percent(&self) -> i32 {
        self.rate_percent
    }

    fn set_paused(&mut self, paused: bool) {
        AudioPipeline::set_paused(self, paused);
    }

    fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        AudioPipeline::seek(self, target_us)
    }

    fn set_volume(&mut self, percent: i32) {
        AudioPipeline::set_volume(self, percent);
    }

    fn set_processing(&mut self, processing: AudioProcessing) {
        AudioPipeline::set_processing(self, processing);
    }

    fn set_normalization_gain_db(&mut self, gain_db: f32) {
        AudioPipeline::set_normalization_gain_db(self, gain_db);
    }

    fn reset_normalization(&mut self) {
        AudioPipeline::reset_normalization(self);
    }

    fn poll(&mut self, file: &File) -> Result<(), ErrorKind> {
        AudioPipeline::poll(self, file)
    }

    fn clock_position_us(&self) -> Option<i64> {
        AudioPipeline::clock_position_us(self)
    }

    fn clock_finished(&self) -> bool {
        AudioPipeline::clock_finished(self)
    }

    fn blocks_received(&self) -> u64 {
        AudioPipeline::blocks_received(self)
    }

    fn input_channels(&self) -> u8 {
        AudioPipeline::input_channels(self)
    }

    fn select_track_at(&mut self, track_id: u32, shown_us: i64) {
        AudioPipeline::select_track_at(self, track_id, shown_us);
    }

    fn has_ended(&self) -> bool {
        AudioPipeline::has_ended(self)
    }

    fn decoder_stuck(&self) -> bool {
        self.is_decoder_stuck()
    }

    fn received_end_us(&self) -> Option<i64> {
        AudioPipeline::received_end_us(self)
    }
}

impl<A: AudioPeer, R: AudioRing, O: AudioOutput> Drop for AudioPipeline<A, R, O> {
    fn drop(&mut self) {
        if let Some(output) = &mut self.output {
            output.stop();
        }
        self.child.stop();
    }
}

enum AudioCmd {
    SetPaused(bool),
    Seek { target_us: i64, generation: u64 },
    SetVolume(i32),
    SetProcessing(AudioProcessing),
    SetNormalizationGain(f32),
    ResetNormalization,
    SetRate(i32),
    SelectTrack { track_id: u32, shown_us: Option<i64> },
    Stop,
}

/// Sentinelle de position d'horloge invalide dans la télémétrie atomique.
const AUDIO_CLOCK_INVALID: i64 = i64::MIN;

struct FinishedGuard(Arc<AtomicBool>);

impl Drop for FinishedGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct AudioThreadTelemetry {
    blocks_received: Arc<AtomicU64>,
    input_channels: Arc<AtomicU8>,
    output_state: Arc<AtomicU8>,
    output_frames_played: Arc<AtomicU64>,
    clock_generation: Arc<AtomicU64>,
    clock_position_us: Arc<AtomicI64>,
    clock_finished: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    decoder_stuck: Arc<AtomicBool>,
    /// [`AUDIO_CLOCK_INVALID`] : aucun son depuis le dernier saut.
    received_end_us: Arc<AtomicI64>,
    /// Issues de bascule de piste, du fil pilote vers le moteur.
    track_results: Arc<Mutex<std::collections::VecDeque<Result<u32, ErrorKind>>>>,
}

impl AudioThreadTelemetry {
    fn new() -> Self {
        Self {
            blocks_received: Arc::new(AtomicU64::new(0)),
            input_channels: Arc::new(AtomicU8::new(0)),
            output_state: Arc::new(AtomicU8::new(AudioOutputState::Pending as u8)),
            output_frames_played: Arc::new(AtomicU64::new(0)),
            clock_generation: Arc::new(AtomicU64::new(0)),
            clock_position_us: Arc::new(AtomicI64::new(AUDIO_CLOCK_INVALID)),
            clock_finished: Arc::new(AtomicBool::new(false)),
            ended: Arc::new(AtomicBool::new(false)),
            decoder_stuck: Arc::new(AtomicBool::new(false)),
            received_end_us: Arc::new(AtomicI64::new(AUDIO_CLOCK_INVALID)),
            track_results: Arc::new(Mutex::new(std::collections::VecDeque::new())),
        }
    }

    fn clone_handles(&self) -> Self {
        Self {
            blocks_received: Arc::clone(&self.blocks_received),
            input_channels: Arc::clone(&self.input_channels),
            output_state: Arc::clone(&self.output_state),
            output_frames_played: Arc::clone(&self.output_frames_played),
            clock_generation: Arc::clone(&self.clock_generation),
            clock_position_us: Arc::clone(&self.clock_position_us),
            clock_finished: Arc::clone(&self.clock_finished),
            ended: Arc::clone(&self.ended),
            decoder_stuck: Arc::clone(&self.decoder_stuck),
            received_end_us: Arc::clone(&self.received_end_us),
            track_results: Arc::clone(&self.track_results),
        }
    }

    fn record_pipeline<A: AudioPeer, R: AudioRing, O: AudioOutput>(&self, pipeline: &AudioPipeline<A, R, O>) {
        let generation = pipeline.clock_generation();
        if self.clock_generation.load(Ordering::Acquire) == generation {
            self.ended.store(pipeline.has_ended(), Ordering::Release);
            let received_end = pipeline.received_end_us().unwrap_or(AUDIO_CLOCK_INVALID);
            self.received_end_us.store(received_end, Ordering::Release);
            if let Some(position_us) = pipeline.clock_position_us() {
                self.clock_finished.store(pipeline.clock_finished(), Ordering::Release);
                self.clock_position_us.store(position_us, Ordering::Release);
                // Un seek peut avoir invalidé la génération pendant la lecture de la position.
                if self.clock_generation.load(Ordering::Acquire) != generation {
                    self.clock_position_us.store(AUDIO_CLOCK_INVALID, Ordering::Release);
                    self.clock_finished.store(false, Ordering::Release);
                }
            } else {
                self.clock_position_us.store(AUDIO_CLOCK_INVALID, Ordering::Release);
                self.clock_finished.store(false, Ordering::Release);
            }
        } else {
            self.clock_position_us.store(AUDIO_CLOCK_INVALID, Ordering::Release);
            self.clock_finished.store(false, Ordering::Release);
        }
        let state = pipeline.output_state();
        if state == AudioOutputState::Active {
            self.output_frames_played.store(pipeline.output_frames_played(), Ordering::Release);
        }
        // Publier `input_channels` et `output_state` avant `blocks_received` garantit que tout observateur qui voit
        // un bloc reçu dispose aussi du nombre de canaux d'entrée et de l'état résolu de la sortie WASAPI.
        self.input_channels.store(pipeline.input_channels(), Ordering::Release);
        self.output_state.store(state as u8, Ordering::Release);
        self.blocks_received.store(pipeline.blocks_received(), Ordering::Release);
    }
}

/// Exécute [`AudioPipeline`] sur un fil dédié afin que le moteur vidéo ne soit jamais bloqué par l'IPC,
/// le lancement du fils, le rééchantillonnage, WASAPI ou l'attente de fin du fils (`Child::stop` / `Child::fail`).
pub struct AudioThread {
    cmd_tx: mpsc::Sender<AudioCmd>,
    notice_rx: mpsc::Receiver<ErrorKind>,
    stop_gate: Arc<StopGate>,
    finished_flag: Arc<AtomicBool>,
    telemetry: AudioThreadTelemetry,
    /// Dernière vitesse demandée au fil du son, en pour cent.
    rate_percent: i32,
}

impl AudioThread {
    /// Lance `utsushi-audio.exe` confiné en AppContainer et confie son pilotage au fil audio dédié.
    /// Le lancement du processus et l'envoi initial de `Hello` s'exécutent dans le fil dédié pour que
    /// le moteur vidéo ne bloque jamais, y compris si `Hello` échoue et déclenche `Child::stop`.
    pub fn spawn(
        supervisor: Arc<Supervisor>,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        file: &File,
        start_us: i64,
        paused: bool,
    ) -> Result<Self, ErrorKind> {
        Self::spawn_with_volume(supervisor, audio_exe, timeouts, file, start_us, paused, 100)
    }

    /// Comme [`Self::spawn`], en fixant le volume initial du pipeline avant le premier bloc PCM.
    pub fn spawn_with_volume(
        supervisor: Arc<Supervisor>,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        file: &File,
        start_us: i64,
        paused: bool,
        volume: i32,
    ) -> Result<Self, ErrorKind> {
        let cloned_file = file.try_clone().map_err(|_| ErrorKind::AudioStopped)?;
        let stop_gate = Arc::new(StopGate::new());
        let output_stop = Arc::clone(&stop_gate);
        Self::spawn_inner(
            cloned_file,
            start_us,
            paused,
            stop_gate,
            Box::new(move || WasapiOutput::open_default_with_stop(Arc::clone(&output_stop))),
            move || Self::start_real_child(&supervisor, audio_exe, timeouts),
            volume,
        )
    }

    /// Comme [`Self::spawn_with_volume`], en ouvrant directement la piste `track_id` du conteneur (`None` : piste par
    /// défaut). Sert à la bascule automatique à l'ouverture (R4) et aux reprises sur la piste suivante.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_track(
        supervisor: Arc<Supervisor>,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        file: &File,
        start_us: i64,
        paused: bool,
        volume: i32,
        track_id: Option<u32>,
    ) -> Result<Self, ErrorKind> {
        let cloned_file = file.try_clone().map_err(|_| ErrorKind::AudioStopped)?;
        let stop_gate = Arc::new(StopGate::new());
        let output_stop = Arc::clone(&stop_gate);
        Self::spawn_inner_with_reopen(
            cloned_file,
            start_us,
            paused,
            stop_gate,
            Box::new(move || WasapiOutput::open_default_with_stop(Arc::clone(&output_stop))),
            move || Self::start_real_child(&supervisor, audio_exe, timeouts),
            volume,
            reopen_audio_file,
            track_id,
        )
    }

    fn start_real_child(
        supervisor: &Supervisor,
        audio_exe: PathBuf,
        timeouts: Timeouts,
    ) -> Result<(Child, PcmRingReader, u64), ErrorKind> {
        let ring = PcmRingReader::create(AUDIO_RING_CAPACITY_BYTES).map_err(|_| ErrorKind::AudioStopped)?;
        let spec = audio_child_spec(audio_exe);
        let (child, expected_handle) =
            spawn_audio_child(supervisor, &spec, &ring, timeouts).map_err(|e| audio_spawn_error_kind(&e))?;
        Ok((child, ring, expected_handle))
    }

    /// Comme [`Self::spawn`], en permettant d'envelopper le `starter` réel (crochet réservé aux tests).
    #[cfg(feature = "test-hooks")]
    pub fn spawn_with_starter_hook<W>(
        supervisor: Arc<Supervisor>,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        file: &File,
        start_us: i64,
        paused: bool,
        wrap_starter: W,
    ) -> Result<Self, ErrorKind>
    where
        W: FnOnce(RealAudioStarter) -> Result<(Child, PcmRingReader, u64), ErrorKind> + Send + 'static,
    {
        let cloned_file = file.try_clone().map_err(|_| ErrorKind::AudioStopped)?;
        let stop_gate = Arc::new(StopGate::new());
        let output_stop = Arc::clone(&stop_gate);
        let real_starter: RealAudioStarter = Box::new(move || Self::start_real_child(&supervisor, audio_exe, timeouts));
        Self::spawn_inner(
            cloned_file,
            start_us,
            paused,
            stop_gate,
            Box::new(move || WasapiOutput::open_default_with_stop(Arc::clone(&output_stop))),
            move || wrap_starter(real_starter),
            100,
        )
    }

    /// Comme [`Self::spawn`], en injectant un echec de reouverture sur **ce pilote uniquement**
    /// (sans etat global : sur en execution parallele, reserve aux tests sous `test-hooks`).
    #[cfg(feature = "test-hooks")]
    pub fn spawn_with_reopen_failure(
        supervisor: Arc<Supervisor>,
        audio_exe: PathBuf,
        timeouts: Timeouts,
        file: &File,
        start_us: i64,
        paused: bool,
    ) -> Result<Self, ErrorKind> {
        let cloned_file = file.try_clone().map_err(|_| ErrorKind::AudioStopped)?;
        let stop_gate = Arc::new(StopGate::new());
        let output_stop = Arc::clone(&stop_gate);
        Self::spawn_inner_with_reopen(
            cloned_file,
            start_us,
            paused,
            stop_gate,
            Box::new(move || WasapiOutput::open_default_with_stop(Arc::clone(&output_stop))),
            move || Self::start_real_child(&supervisor, audio_exe, timeouts),
            100,
            |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected audio reopen failure")),
            None,
        )
    }

    /// Lance le fil audio dédié à partir de composants déjà construits (utile aux tests).
    pub fn spawn_from_parts<A, R, O>(
        child: A,
        ring: R,
        expected_handle: u64,
        open_output: fn() -> Result<O, AudioOutputError>,
        file: File,
        start_us: i64,
        paused: bool,
    ) -> Result<Self, ErrorKind>
    where
        A: AudioPeer + Send + 'static,
        R: AudioRing + Send + 'static,
        O: AudioOutput + 'static,
    {
        Self::spawn_from_parts_with_volume(child, ring, expected_handle, open_output, file, start_us, paused, 100)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_from_parts_with_volume<A, R, O>(
        child: A,
        ring: R,
        expected_handle: u64,
        open_output: fn() -> Result<O, AudioOutputError>,
        file: File,
        start_us: i64,
        paused: bool,
        volume: i32,
    ) -> Result<Self, ErrorKind>
    where
        A: AudioPeer + Send + 'static,
        R: AudioRing + Send + 'static,
        O: AudioOutput + 'static,
    {
        let stop_gate = Arc::new(StopGate::new());
        let finished_flag = Arc::new(AtomicBool::new(false));
        let telemetry = AudioThreadTelemetry::new();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (notice_tx, notice_rx) = mpsc::channel();
        let thread_stop = Arc::clone(&stop_gate);
        let thread_finished = Arc::clone(&finished_flag);
        let thread_telemetry = telemetry.clone_handles();
        let _ = thread::Builder::new()
            .name("utsushi-audio-driver".into())
            .spawn(move || {
                let _finished = FinishedGuard(thread_finished);
                let pipeline = AudioPipeline::from_parts_with_stop(
                    child,
                    ring,
                    expected_handle,
                    Box::new(open_output),
                    start_us,
                    paused,
                    Arc::clone(&thread_stop),
                    volume,
                );
                run_audio_thread(pipeline, &file, &cmd_rx, &notice_tx, &thread_stop, &thread_telemetry);
                drop(file);
                drop(cmd_rx);
                drop(notice_tx);
            })
            .map_err(|_| ErrorKind::AudioStopped)?;
        Ok(Self { cmd_tx, notice_rx, stop_gate, finished_flag, telemetry, rate_percent: 100 })
    }

    /// Lance le fil audio dédié en exécutant `starter` en arrière-plan (utile aux tests d'échec `Hello`).
    pub fn spawn_with_starter<A, R, O, F>(
        file: File,
        start_us: i64,
        paused: bool,
        open_output: fn() -> Result<O, AudioOutputError>,
        starter: F,
    ) -> Result<Self, ErrorKind>
    where
        A: AudioPeer + Send + 'static,
        R: AudioRing + Send + 'static,
        O: AudioOutput + 'static,
        F: FnOnce() -> Result<(A, R, u64), ErrorKind> + Send + 'static,
    {
        let stop_gate = Arc::new(StopGate::new());
        Self::spawn_inner(file, start_us, paused, stop_gate, Box::new(open_output), starter, 100)
    }

    fn spawn_inner<A, R, O, F>(
        file: File,
        start_us: i64,
        paused: bool,
        stop_gate: Arc<StopGate>,
        open_output: OpenOutputFn<O>,
        starter: F,
        initial_volume: i32,
    ) -> Result<Self, ErrorKind>
    where
        A: AudioPeer + Send + 'static,
        R: AudioRing + Send + 'static,
        O: AudioOutput + 'static,
        F: FnOnce() -> Result<(A, R, u64), ErrorKind> + Send + 'static,
    {
        Self::spawn_inner_with_reopen(
            file,
            start_us,
            paused,
            stop_gate,
            open_output,
            starter,
            initial_volume,
            reopen_audio_file,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inner_with_reopen<A, R, O, F, G>(
        file: File,
        start_us: i64,
        paused: bool,
        stop_gate: Arc<StopGate>,
        open_output: OpenOutputFn<O>,
        starter: F,
        initial_volume: i32,
        reopen: G,
        track_id: Option<u32>,
    ) -> Result<Self, ErrorKind>
    where
        A: AudioPeer + Send + 'static,
        R: AudioRing + Send + 'static,
        O: AudioOutput + 'static,
        F: FnOnce() -> Result<(A, R, u64), ErrorKind> + Send + 'static,
        G: FnOnce(&File) -> io::Result<File> + Send + 'static,
    {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (notice_tx, notice_rx) = mpsc::channel();
        let finished_flag = Arc::new(AtomicBool::new(false));
        let telemetry = AudioThreadTelemetry::new();
        let thread_stop = Arc::clone(&stop_gate);
        let thread_finished = Arc::clone(&finished_flag);
        let thread_telemetry = telemetry.clone_handles();
        let _ = thread::Builder::new()
            .name("utsushi-audio-driver".into())
            .spawn(move || {
                let _finished = FinishedGuard(thread_finished);
                // Bloc interne pour fermer fichier, canaux et ressources avant le passage de `finished_flag` à `true`.
                {
                    let file = file;
                    let cmd_rx = cmd_rx;
                    let notice_tx = notice_tx;
                    let open_output = open_output;
                    let starter = starter;
                    let reopen = reopen;
                    if thread_stop.is_stopped() {
                        return;
                    }
                    // Prepare le `FILE_OBJECT` independant avant la barriere et avant la boucle `poll`,
                    // pour que `Child::open_nowait` ne fasse ensuite que `DuplicateHandle`.
                    let file = match reopen(&file) {
                        Ok(independent) => independent,
                        Err(_) => {
                            if !thread_stop.is_stopped() {
                                let _ = notice_tx.send(ErrorKind::AudioStopped);
                            }
                            return;
                        }
                    };
                    if thread_stop.is_stopped() {
                        return;
                    }
                    let (mut child, ring, expected_handle) = match starter() {
                        Ok(parts) => parts,
                        Err(kind) => {
                            if !thread_stop.is_stopped() {
                                let _ = notice_tx.send(kind);
                            }
                            return;
                        }
                    };
                    if thread_stop.is_stopped() {
                        child.stop();
                        drop(ring);
                        return;
                    }
                    let pipeline = AudioPipeline::from_parts_with_stop(
                        child,
                        ring,
                        expected_handle,
                        open_output,
                        start_us,
                        paused,
                        Arc::clone(&thread_stop),
                        initial_volume,
                    )
                    .with_track(track_id);
                    run_audio_thread(pipeline, &file, &cmd_rx, &notice_tx, &thread_stop, &thread_telemetry);
                }
            })
            .map_err(|_| ErrorKind::AudioStopped)?;
        Ok(Self { cmd_tx, notice_rx, stop_gate, finished_flag, telemetry, rate_percent: 100 })
    }

    /// Barrière d'arrêt prioritaire partagée avec le fil audio.
    pub fn stop_gate(&self) -> Arc<StopGate> {
        Arc::clone(&self.stop_gate)
    }

    /// Signal passant à `true` une fois le fil de pilotage terminé et ses poignées libérées.
    pub fn finished_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.finished_flag)
    }

    /// Nombre de blocs PCM validés reçus par le pipeline dans le fil de pilotage.
    pub fn blocks_received(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.telemetry.blocks_received)
    }

    /// État d'ouverture de la sortie audio (WASAPI) encodé en [`AudioOutputState`].
    pub fn output_state(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.telemetry.output_state)
    }

    /// Nombre de trames consommées par la sortie audio (WASAPI) observé par le fil de pilotage.
    pub fn output_frames_played(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.telemetry.output_frames_played)
    }
}

fn drain_audio_cmds<A: AudioPeer, R: AudioRing, O: AudioOutput>(
    pipeline: &mut AudioPipeline<A, R, O>,
    cmd_rx: &mpsc::Receiver<AudioCmd>,
    stop_gate: &StopGate,
    first: Option<AudioCmd>,
) -> Result<bool, ErrorKind> {
    let mut pending_seek: Option<(i64, u64)> = None;
    let mut next = first;
    loop {
        if stop_gate.is_stopped() {
            return Ok(false);
        }
        let cmd = match next.take() {
            Some(cmd) => cmd,
            None => match cmd_rx.try_recv() {
                Ok(cmd) => cmd,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Ok(false),
            },
        };
        match cmd {
            AudioCmd::SetPaused(p) => {
                // Preserver l'ordre des commandes : vider le tampon et envoyer le Seek avant toute reprise.
                if let Some((target_us, generation)) = pending_seek.take() {
                    pipeline.seek(target_us)?;
                    pipeline.set_clock_generation(generation);
                    if stop_gate.is_stopped() {
                        return Ok(false);
                    }
                }
                pipeline.set_paused(p);
            }
            AudioCmd::Seek { target_us, generation } => pending_seek = Some((target_us, generation)),
            AudioCmd::SetVolume(percent) => pipeline.set_volume(percent),
            AudioCmd::SetProcessing(processing) => pipeline.set_processing(processing),
            AudioCmd::SetNormalizationGain(gain_db) => pipeline.set_normalization_gain_db(gain_db),
            AudioCmd::ResetNormalization => pipeline.reset_normalization(),
            AudioCmd::SetRate(percent) => pipeline.set_rate(percent),
            AudioCmd::SelectTrack { track_id, shown_us: Some(shown_us) } => {
                pipeline.select_track_at(track_id, shown_us);
            }
            AudioCmd::SelectTrack { track_id, shown_us: None } => pipeline.select_track(track_id),
            AudioCmd::Stop => return Ok(false),
        }
    }
    if stop_gate.is_stopped() {
        return Ok(false);
    }
    if let Some((target_us, generation)) = pending_seek {
        pipeline.seek(target_us)?;
        pipeline.set_clock_generation(generation);
    }
    Ok(true)
}

fn run_audio_thread<A: AudioPeer, R: AudioRing, O: AudioOutput>(
    mut pipeline: AudioPipeline<A, R, O>,
    file: &File,
    cmd_rx: &mpsc::Receiver<AudioCmd>,
    notice_tx: &mpsc::Sender<ErrorKind>,
    stop_gate: &StopGate,
    telemetry: &AudioThreadTelemetry,
) {
    let mut pending_cmd: Option<AudioCmd> = None;
    loop {
        match drain_audio_cmds(&mut pipeline, cmd_rx, stop_gate, pending_cmd.take()) {
            Ok(true) => {}
            Ok(false) => return,
            Err(kind) => {
                telemetry.decoder_stuck.store(pipeline.is_decoder_stuck(), Ordering::Release);
                drop(pipeline);
                if !stop_gate.is_stopped() {
                    let _ = notice_tx.send(kind);
                }
                return;
            }
        }
        if stop_gate.is_stopped() {
            return;
        }
        if let Err(kind) = pipeline.poll(file) {
            telemetry.record_pipeline(&pipeline);
            telemetry.decoder_stuck.store(pipeline.is_decoder_stuck(), Ordering::Release);
            drop(pipeline);
            if !stop_gate.is_stopped() {
                let _ = notice_tx.send(kind);
            }
            return;
        }
        telemetry.record_pipeline(&pipeline);
        if let Some(result) = pipeline.take_track_result()
            && let Ok(mut results) = telemetry.track_results.lock()
        {
            results.push_back(result);
        }
        if stop_gate.is_stopped() {
            return;
        }
        match cmd_rx.recv_timeout(AUDIO_THREAD_POLL) {
            Ok(cmd) => pending_cmd = Some(cmd),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

impl AudioControl for AudioThread {
    fn set_paused(&mut self, paused: bool) {
        let _ = self.cmd_tx.send(AudioCmd::SetPaused(paused));
    }

    fn seek(&mut self, target_us: i64) -> Result<(), ErrorKind> {
        let generation = self.telemetry.clock_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.telemetry.clock_position_us.store(AUDIO_CLOCK_INVALID, Ordering::Release);
        self.telemetry.clock_finished.store(false, Ordering::Release);
        self.telemetry.ended.store(false, Ordering::Release);
        self.telemetry.received_end_us.store(AUDIO_CLOCK_INVALID, Ordering::Release);
        let _ = self.cmd_tx.send(AudioCmd::Seek { target_us, generation });
        Ok(())
    }

    fn set_volume(&mut self, percent: i32) {
        let _ = self.cmd_tx.send(AudioCmd::SetVolume(percent));
    }

    fn set_processing(&mut self, processing: AudioProcessing) {
        let _ = self.cmd_tx.send(AudioCmd::SetProcessing(processing));
    }

    fn set_normalization_gain_db(&mut self, gain_db: f32) {
        let _ = self.cmd_tx.send(AudioCmd::SetNormalizationGain(gain_db));
    }

    fn reset_normalization(&mut self) {
        let _ = self.cmd_tx.send(AudioCmd::ResetNormalization);
    }

    fn set_rate(&mut self, percent: i32) {
        self.rate_percent = percent.clamp(25, 400);
        let _ = self.cmd_tx.send(AudioCmd::SetRate(self.rate_percent));
    }

    fn rate_percent(&self) -> i32 {
        self.rate_percent
    }

    fn select_track(&mut self, track_id: u32) {
        let _ = self.cmd_tx.send(AudioCmd::SelectTrack { track_id, shown_us: None });
    }

    fn select_track_at(&mut self, track_id: u32, shown_us: i64) {
        let _ = self.cmd_tx.send(AudioCmd::SelectTrack { track_id, shown_us: Some(shown_us) });
    }

    fn has_ended(&self) -> bool {
        self.telemetry.ended.load(Ordering::Acquire)
    }

    fn decoder_stuck(&self) -> bool {
        self.telemetry.decoder_stuck.load(Ordering::Acquire)
    }

    fn received_end_us(&self) -> Option<i64> {
        Some(self.telemetry.received_end_us.load(Ordering::Acquire)).filter(|&us| us != AUDIO_CLOCK_INVALID)
    }

    fn take_track_result(&mut self) -> Option<Result<u32, ErrorKind>> {
        self.telemetry.track_results.lock().ok()?.pop_front()
    }

    fn poll(&mut self, _file: &File) -> Result<(), ErrorKind> {
        match self.notice_rx.try_recv() {
            Ok(kind) => Err(kind),
            Err(mpsc::TryRecvError::Empty) => Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => Err(ErrorKind::AudioStopped),
        }
    }

    fn clock_position_us(&self) -> Option<i64> {
        let position = self.telemetry.clock_position_us.load(Ordering::Acquire);
        (position != AUDIO_CLOCK_INVALID).then_some(position)
    }

    fn clock_finished(&self) -> bool {
        self.telemetry.clock_position_us.load(Ordering::Acquire) != AUDIO_CLOCK_INVALID
            && self.telemetry.clock_finished.load(Ordering::Acquire)
    }

    fn blocks_received(&self) -> u64 {
        self.telemetry.blocks_received.load(Ordering::Acquire)
    }

    fn input_channels(&self) -> u8 {
        self.telemetry.input_channels.load(Ordering::Acquire)
    }

    fn exit_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(Arc::clone(&self.finished_flag))
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        // Drop n'attend jamais (aucun verrou applicatif, aucune attente OS/COM) : lève le drapeau atomique partagé
        // (silence immédiat dans WASAPI et arrêt des nouveaux appels AudioPipeline), puis réveille le pilote.
        // Canal `std::sync::mpsc` non borné : `send` ne bloque jamais sur une file pleine ni sur le récepteur.
        // Le Job Object (`KILL_ON_JOB_CLOSE`) garantit l'absence d'orphelin si le principal quitte avant.
        self.stop_gate.stop();
        let _ = self.cmd_tx.send(AudioCmd::Stop);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use utsushi_ipc::Role;

    use super::*;

    struct MockAudioPeer {
        events: VecDeque<ChildEvent>,
        sent: Arc<Mutex<Vec<Message>>>,
        seeks: Arc<Mutex<Vec<(u32, SeekMode, i64)>>>,
        stopped: Arc<AtomicBool>,
    }

    impl MockAudioPeer {
        fn new(events: impl IntoIterator<Item = ChildEvent>) -> Self {
            Self {
                events: events.into_iter().collect(),
                sent: Arc::new(Mutex::new(Vec::new())),
                seeks: Arc::new(Mutex::new(Vec::new())),
                stopped: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl AudioPeer for MockAudioPeer {
        fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
            self.events.pop_front()
        }

        fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
            Ok(())
        }

        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
            self.seeks.lock().expect("seeks").push((epoch, mode, target_us));
            Ok(())
        }

        fn send(&mut self, message: Message) -> Result<(), SendError> {
            self.sent.lock().expect("sent").push(message);
            Ok(())
        }

        fn stop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    struct MockRing {
        format: Option<PcmFormat>,
    }

    impl MockRing {
        fn new() -> Self {
            Self { format: None }
        }
    }

    impl AudioRing for MockRing {
        fn accept_init(&mut self, ring: &AudioRingInit, _expected_handle: u64) -> Result<PcmFormat, RingError> {
            let fmt = PcmFormat::new(ring.sample_rate, ring.channels).expect("format");
            self.format = Some(fmt);
            Ok(fmt)
        }

        fn read_block<'a>(
            &mut self,
            _offset_bytes: u32,
            frames: u32,
            pts_us: i64,
            out: &'a mut Vec<f32>,
        ) -> Result<ValidatedPcmBlock<'a>, RingError> {
            let fmt = self.format.expect("init");
            out.clear();
            out.resize(usize::try_from(frames).expect("frames") * usize::from(fmt.channels()), 0.25);
            let _ = pts_us;
            ValidatedPcmBlock::validate(fmt, out.as_slice()).map_err(|_| RingError::OutOfBounds)
        }

        fn reset_pts(&mut self) {}
    }

    struct MockOutput {
        saturated: bool,
        pushed: Arc<Mutex<usize>>,
    }

    thread_local! {
        static MOCK_SATURATED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static MOCK_PUSHED: std::cell::RefCell<Arc<Mutex<usize>>> = std::cell::RefCell::new(Arc::new(Mutex::new(0)));
    }

    fn open_mock_output() -> Result<MockOutput, AudioOutputError> {
        let saturated = MOCK_SATURATED.with(std::cell::Cell::get);
        let pushed = MOCK_PUSHED.with(|c| Arc::clone(&c.borrow()));
        Ok(MockOutput { saturated, pushed })
    }

    impl AudioOutput for MockOutput {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u8 {
            2
        }

        fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
            if self.saturated {
                return Ok(0);
            }
            *self.pushed.lock().expect("pushed") += samples.len();
            Ok(samples.len())
        }

        fn play(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }

        fn pause(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }

        fn clear(&mut self) {}
        fn stop(&mut self) {}

        fn is_device_lost(&self) -> bool {
            false
        }

        fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
            Ok(false)
        }
    }

    fn dummy_file() -> File {
        File::open(std::env::current_exe().expect("exe")).expect("open exe")
    }

    fn ring_init(epoch: u32) -> ChildEvent {
        ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch,
            handle: 42,
            capacity_bytes: 256 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "test".to_string(),
        }))
    }

    // --- Vitesse (lot S.8) -----------------------------------------------------------------------------------

    /// Anneau qui rend un 440 Hz continu (l'horodatage du bloc donne sa phase).
    struct SineRing(MockRing);

    impl AudioRing for SineRing {
        fn accept_init(&mut self, ring: &AudioRingInit, expected: u64) -> Result<PcmFormat, RingError> {
            self.0.accept_init(ring, expected)
        }

        fn read_block<'a>(
            &mut self,
            _offset_bytes: u32,
            frames: u32,
            pts_us: i64,
            out: &'a mut Vec<f32>,
        ) -> Result<ValidatedPcmBlock<'a>, RingError> {
            let first = pts_us * 48 / 1_000;
            out.clear();
            out.extend((0..i64::from(frames)).flat_map(|n| {
                let value = (0.5 * (std::f64::consts::TAU * 440.0 * (first + n) as f64 / 48_000.0).sin()) as f32;
                [value, value]
            }));
            ValidatedPcmBlock::validate(self.0.format.expect("init"), out.as_slice())
                .map_err(|_| RingError::OutOfBounds)
        }

        fn reset_pts(&mut self) {}
    }

    /// Un seul événement par tour : la vitesse peut changer entre deux blocs.
    struct OneByOne(MockAudioPeer, bool);

    impl AudioPeer for OneByOne {
        fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
            self.1 = !self.1;
            if self.1 { self.0.next_event(wait) } else { None }
        }
        fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
            self.0.open(file, epoch, start_us)
        }
        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
            self.0.seek(epoch, mode, target_us)
        }
        fn send(&mut self, message: Message) -> Result<(), SendError> {
            self.0.send(message)
        }
        fn stop(&mut self) {
            self.0.stop();
        }
    }

    thread_local! {
        static CAPTURED: std::cell::RefCell<Arc<Mutex<Vec<f32>>>> = std::cell::RefCell::default();
    }

    struct CaptureOutput(Arc<Mutex<Vec<f32>>>);

    impl AudioOutput for CaptureOutput {
        fn sample_rate(&self) -> u32 {
            48_000
        }
        fn channels(&self) -> u8 {
            2
        }
        fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
            self.0.lock().expect("capture").extend_from_slice(samples);
            Ok(samples.len())
        }
        fn play(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }
        fn pause(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }
        fn clear(&mut self) {}
        fn stop(&mut self) {}
        fn is_device_lost(&self) -> bool {
            false
        }
        fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
            Ok(true)
        }
    }

    /// Joue `blocks` blocs de 20 ms, la vitesse de chacun donnée par `rate`, et rend le canal gauche entendu.
    fn play_blocks(blocks: u32, rate: impl Fn(u32) -> i32) -> Vec<f32> {
        let captured = Arc::new(Mutex::new(Vec::new()));
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(&captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        let events =
            std::iter::once(ring_init(1)).chain((0..blocks).map(|n| block_ready(1, 0, 960, i64::from(n) * 20_000)));
        let peer = OneByOne(MockAudioPeer::new(events), false);
        let mut pipeline = AudioPipeline::from_parts(peer, SineRing(MockRing::new()), 42, open, 0, false);
        let file = dummy_file();
        pipeline.poll(&file).expect("tampon");
        for n in 0..blocks {
            pipeline.set_rate(rate(n));
            pipeline.poll(&file).expect("bloc");
        }
        let heard = captured.lock().expect("capture");
        heard.iter().step_by(2).copied().collect()
    }

    // --- Égaliseur (lot E2) ----------------------------------------------------------------------------------

    /// Coupe les bandes 250 Hz et 1 kHz : le 440 Hz de l'anneau tombe nettement.
    const CUT_MIDS: [i8; 5] = [0, -12, -12, 0, 0];

    fn equalized(gains: [i8; 5], night: bool) -> AudioProcessing {
        AudioProcessing { equalizer_db: gains, night_mode: night, ..AudioProcessing::default() }
    }

    /// Joue des blocs de 20 ms depuis une source à `rate` Hz, `processing` donnant les réglages avant chaque bloc.
    /// Rend le canal gauche entendu et si le limiteur est engagé à la fin.
    fn play_processed(blocks: u32, rate: u32, processing: impl Fn(u32) -> AudioProcessing) -> (Vec<f32>, bool) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(&captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        let init = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: 256 * 1024,
            sample_rate: rate,
            channels: 2,
            decoder: "test".to_string(),
        }));
        let events = std::iter::once(init).chain((0..blocks).map(|n| block_ready(1, 0, 960, i64::from(n) * 20_000)));
        let peer = OneByOne(MockAudioPeer::new(events), false);
        let mut pipeline = AudioPipeline::from_parts(peer, SineRing(MockRing::new()), 42, open, 0, false);
        pipeline.set_processing(processing(0));
        let file = dummy_file();
        pipeline.poll(&file).expect("tampon");
        for n in 0..blocks {
            pipeline.set_processing(processing(n));
            pipeline.poll(&file).expect("bloc");
        }
        let engaged = pipeline.limiter_engaged;
        let heard = captured.lock().expect("capture");
        (heard.iter().step_by(2).copied().collect(), engaged)
    }

    fn peak(signal: &[f32]) -> f32 {
        signal.iter().fold(0.0, |max, s| max.max(s.abs()))
    }

    #[test]
    fn given_a_flat_equalizer_when_playing_then_the_sound_is_bit_exact_and_the_limiter_stays_out() {
        let (heard, engaged) = play_processed(5, 48_000, |_| AudioProcessing::default());
        assert!(!engaged);
        assert_eq!(heard.len(), 5 * 960);
        for (n, s) in heard.iter().enumerate() {
            let expected = (0.5 * (std::f64::consts::TAU * 440.0 * n as f64 / 48_000.0).sin()) as f32;
            assert_eq!(s.to_bits(), expected.to_bits(), "échantillon {n}");
        }
    }

    #[test]
    fn given_an_equalizer_when_a_new_file_starts_then_its_first_block_is_already_equalized() {
        let (heard, engaged) = play_processed(10, 48_000, |_| equalized(CUT_MIDS, false));
        assert!(engaged, "le limiteur est engagé dès que l'égaliseur n'est pas plat");
        assert!(peak(&heard[..960]) < 0.25, "premier bloc : {}", peak(&heard[..960]));
    }

    #[test]
    fn given_night_mode_playing_when_a_band_changes_then_it_applies_on_the_fly_without_a_click() {
        let (heard, engaged) = play_processed(40, 48_000, |n| equalized(if n < 20 { [0; 5] } else { CUT_MIDS }, true));
        assert!(engaged);
        let before = peak(&heard[15 * 960..19 * 960]);
        let after = peak(&heard[30 * 960..]);
        // Le Mode nuit rattrape une partie de la coupe : la référence est un fichier réglé ainsi dès le début.
        let (reference, _) = play_processed(40, 48_000, |_| equalized(CUT_MIDS, true));
        let reference = peak(&reference[30 * 960..]);
        assert!(after < 0.8 * before, "avant {before}, après {after}");
        assert!((after - reference).abs() < 0.02, "après {after}, attendu {reference}");
        let delta = heard.windows(2).fold(0.0f32, |max, w| max.max((w[1] - w[0]).abs()));
        assert!(delta < 0.06, "claquement : {delta}");
    }

    #[test]
    fn given_an_8_khz_file_when_the_12_khz_band_is_raised_then_it_is_ignored() {
        let (flat, _) = play_processed(10, 8_000, |_| AudioProcessing::default());
        let (heard, engaged) = play_processed(10, 8_000, |_| equalized([0, 0, 0, 0, 6], false));
        assert!(!engaged);
        assert!(!heard.is_empty() && heard == flat, "le son ne doit pas changer (ni marge ni filtre)");
    }

    #[test]
    fn given_an_audio_track_switched_to_8_khz_when_the_12_khz_band_is_raised_then_it_is_ignored() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut pipeline = recording_like_pipeline(&captured);
        pipeline.set_processing(equalized([0, 0, 0, 0, 6], false));
        pipeline.poll(&dummy_file()).expect("tampon");
        assert!(!pipeline.equalizer.as_ref().expect("égaliseur").is_bypassed());
        pipeline.adopt_track_format(8_000, 2).expect("autre piste");
        assert!(pipeline.equalizer.as_ref().expect("égaliseur").is_bypassed());
    }

    #[test]
    fn given_an_equalized_playback_when_seeking_then_the_filters_and_the_limiter_start_from_zero() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(&captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        let peer = MockAudioPeer::new([ChildEvent::Message(Message::Hello { role: Role::Audio }), ring_init(1)]);
        let mut pipeline = AudioPipeline::from_parts(peer, SineRing(MockRing::new()), 42, open, 0, false);
        pipeline.set_processing(equalized([12, 0, -12, 0, 6], false));
        let file = dummy_file();
        pipeline.poll(&file).expect("init");
        for n in 0..5 {
            pipeline.child.events.push_back(block_ready(1, 0, 960, i64::from(n) * 20_000));
            pipeline.poll(&file).expect("bloc");
        }
        let first_block = captured.lock().expect("capture")[..].to_vec();
        let first_len = first_block.len() / 5;
        pipeline.seek(0).expect("saut");
        assert!(!pipeline.limiter_engaged, "le limiteur repart de zéro");
        captured.lock().expect("capture").clear();
        pipeline.child.events.push_back(block_ready(2, 0, 960, 0));
        pipeline.poll(&file).expect("bloc après saut");
        let replayed = captured.lock().expect("capture");
        // Aucun reste des filtres : le même bloc sonne au bit près comme au tout début.
        assert!(!replayed.is_empty() && replayed.len() <= first_len + 1_000);
        assert_eq!(replayed[..], first_block[..replayed.len()]);
    }

    #[test]
    fn given_a_playing_equalizer_when_back_to_flat_then_the_sound_returns_bit_exact_without_losing_frames() {
        let (heard, engaged) = play_processed(40, 48_000, |n| equalized(if n < 20 { CUT_MIDS } else { [0; 5] }, false));
        assert!(!engaged, "le limiteur se retire avec l'égaliseur");
        assert_eq!(heard.len(), 40 * 960, "aucune trame perdue ni ajoutée");
        for (n, s) in heard.iter().enumerate().skip(30 * 960) {
            let expected = (0.5 * (std::f64::consts::TAU * 440.0 * n as f64 / 48_000.0).sin()) as f32;
            assert_eq!(s.to_bits(), expected.to_bits(), "échantillon {n}");
        }
        let delta = heard.windows(2).fold(0.0f32, |max, w| max.max((w[1] - w[0]).abs()));
        assert!(delta < 0.06, "claquement : {delta}");
    }

    // --- Borne des crêtes avant le volume ----------------------------------------------------------------------

    /// Anneau dont l'échantillon de la trame `n` vaut `self.1(n)`, sur toutes les voies.
    struct WaveRing(MockRing, fn(i64) -> f32);

    impl AudioRing for WaveRing {
        fn accept_init(&mut self, ring: &AudioRingInit, expected: u64) -> Result<PcmFormat, RingError> {
            self.0.accept_init(ring, expected)
        }

        fn read_block<'a>(
            &mut self,
            _offset_bytes: u32,
            frames: u32,
            pts_us: i64,
            out: &'a mut Vec<f32>,
        ) -> Result<ValidatedPcmBlock<'a>, RingError> {
            let format = self.0.format.expect("init");
            let first = pts_us * 48 / 1_000;
            out.clear();
            out.extend(
                (first..first + i64::from(frames))
                    .flat_map(|n| std::iter::repeat_n(self.1(n), usize::from(format.channels()))),
            );
            ValidatedPcmBlock::validate(format, out.as_slice()).map_err(|_| RingError::NonFiniteSample)
        }

        fn reset_pts(&mut self) {}
    }

    /// Joue des blocs de 20 ms à `channels` voies, le dernier de `last_frames` trames, puis la fin du flux.
    /// `processing` donne les réglages avant chaque bloc. Rend les deux voies entendues, ou l'erreur de lecture.
    fn play_wave(
        channels: u8,
        volume: i32,
        wave: fn(i64) -> f32,
        last_frames: u32,
        processing: impl Fn(u32) -> AudioProcessing,
    ) -> (Vec<f32>, Result<(), ErrorKind>) {
        play_normalized(channels, volume, wave, last_frames, processing, |_| None)
    }

    /// Comme `play_wave`, `gain` donnant le gain de normalisation à appliquer avant chaque bloc.
    fn play_normalized(
        channels: u8,
        volume: i32,
        wave: fn(i64) -> f32,
        last_frames: u32,
        processing: impl Fn(u32) -> AudioProcessing,
        gain: impl Fn(u32) -> Option<f32>,
    ) -> (Vec<f32>, Result<(), ErrorKind>) {
        const BLOCKS: u32 = 20;
        let captured = Arc::new(Mutex::new(Vec::new()));
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(&captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        let init = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: 256 * 1024,
            sample_rate: 48_000,
            channels,
            decoder: "test".to_string(),
        }));
        let blocks = (0..BLOCKS)
            .map(|n| block_ready(1, 0, if n + 1 == BLOCKS { last_frames } else { 960 }, i64::from(n) * 20_000));
        let eos = std::iter::once(ChildEvent::Message(Message::Eos { epoch: 1 }));
        let peer = OneByOne(MockAudioPeer::new(std::iter::once(init).chain(blocks).chain(eos)), false);
        let mut pipeline = AudioPipeline::from_parts(peer, WaveRing(MockRing::new(), wave), 42, open, 0, false);
        pipeline.set_volume(volume);
        pipeline.set_processing(processing(0));
        if let Some(gain) = gain(0) {
            pipeline.set_normalization_gain_db(gain);
        }
        let file = dummy_file();
        let mut played = pipeline.poll(&file);
        for n in 0..=BLOCKS {
            pipeline.set_processing(processing(n.min(BLOCKS - 1)));
            if let Some(gain) = gain(n.min(BLOCKS - 1)) {
                pipeline.set_normalization_gain_db(gain);
            }
            played = played.and_then(|()| pipeline.poll(&file));
        }
        let heard = captured.lock().expect("capture").clone();
        (heard, played)
    }

    /// Trame abîmée : 22 fois le maximum, des deux signes.
    fn broken(n: i64) -> f32 {
        if n % 2 == 0 { 22.0 } else { -22.0 }
    }

    #[test]
    fn given_mono_or_stereo_peaks_up_to_2_when_playing_then_the_sound_is_bit_exact() {
        const PEAKS: [f32; 8] = [2.0, -2.0, 1.05, -1.05, 1.0, -1.0, 0.123, -0.0];
        for channels in [1, 2] {
            for (volume, gain) in [(100, 1.0f32), (10, 0.1)] {
                let (heard, played) =
                    play_wave(channels, volume, |n| PEAKS[n as usize % 8], 960, |_| AudioProcessing::default());
                played.expect("lecture");
                assert_eq!(heard.len(), 20 * 960 * 2);
                for (i, s) in heard.iter().enumerate() {
                    let expected = PEAKS[i / 2 % 8] * gain;
                    assert_eq!(s.to_bits(), expected.to_bits(), "{channels} voies, {volume} %, échantillon {i}");
                }
            }
        }
    }

    #[test]
    fn given_a_broken_frame_when_the_volume_is_low_then_the_sound_stays_within_twice_the_volume() {
        for channels in [1, 2] {
            // À 100 %, la file de sortie ramène ensuite ces 2,0 à 1,0 (`output.rs`).
            for (volume, limit) in [(10, 0.2f32), (100, 2.0)] {
                let (heard, played) = play_wave(channels, volume, broken, 960, |_| AudioProcessing::default());
                played.expect("lecture");
                assert_eq!(heard.len(), 20 * 960 * 2);
                for (i, s) in heard.iter().enumerate() {
                    let expected = if i / 2 % 2 == 0 { limit } else { -limit };
                    assert_eq!(*s, expected, "{channels} voies, {volume} %, échantillon {i}");
                }
            }
        }
    }

    #[test]
    fn given_a_broken_sound_when_the_equalizer_goes_flat_then_the_way_out_of_the_limiter_is_bounded_too() {
        let (heard, played) =
            play_wave(2, 10, broken, 960, |n| equalized(if n < 10 { CUT_MIDS } else { [0; 5] }, false));
        played.expect("lecture");
        assert_eq!(heard.len(), 20 * 960 * 2);
        assert_eq!(peak(&heard), 0.2);
    }

    #[test]
    fn given_a_broken_sound_when_the_film_ends_as_the_limiter_engages_then_its_last_frames_are_bounded() {
        let night_at_last_block = |n| equalized([0; 5], n == 19);
        let (heard, played) = play_wave(2, 10, broken, 100, night_at_last_block);
        played.expect("lecture");
        assert_eq!(heard.len(), (19 * 960 + 100) * 2);
        assert!(peak(&heard[19 * 960 * 2..]) <= 0.2, "fin : {}", peak(&heard[19 * 960 * 2..]));
    }

    #[test]
    fn given_a_broken_sound_when_night_mode_or_the_equalizer_starts_while_playing_then_the_ramp_is_bounded_too() {
        let peaks = [([0; 5], true), (CUT_MIDS, false)].map(|(gains, night)| {
            let processing = |n| if n < 10 { AudioProcessing::default() } else { equalized(gains, night) };
            let (heard, played) = play_wave(2, 10, broken, 960, processing);
            played.expect("lecture");
            assert_eq!(heard.len(), 20 * 960 * 2);
            peak(&heard)
        });
        assert!(peaks.iter().all(|p| *p <= 0.2), "mode nuit, égaliseur : {peaks:?}");
    }

    // --- Normalisation (#7) ----------------------------------------------------------------------------------

    fn flat(_: u32) -> AudioProcessing {
        AudioProcessing::default()
    }

    #[test]
    fn given_no_loudness_source_when_playing_then_the_sound_is_bit_exact_as_before() {
        const PEAKS: [f32; 8] = [2.0, -2.0, 1.05, -1.05, 1.0, -1.0, 0.123, -0.0];
        for channels in [1, 2] {
            for (volume, scale) in [(100, 1.0f32), (10, 0.1)] {
                // Jamais de gain, puis des valeurs inexploitables : même son.
                for given in [None, Some(0.0), Some(f32::NAN), Some(f32::INFINITY)] {
                    let (heard, played) =
                        play_normalized(channels, volume, |n| PEAKS[n as usize % 8], 960, flat, |_| given);
                    played.expect("lecture");
                    assert_eq!(heard.len(), 20 * 960 * 2);
                    for (i, s) in heard.iter().enumerate() {
                        let expected = PEAKS[i / 2 % 8] * scale;
                        assert_eq!(s.to_bits(), expected.to_bits(), "{channels} voies, {given:?}, échantillon {i}");
                    }
                }
            }
        }
    }

    fn quiet(n: i64) -> f32 {
        if n % 96 < 48 { 0.1 } else { -0.1 }
    }

    #[test]
    fn given_a_gain_before_the_first_sound_when_playing_then_the_first_block_already_has_it() {
        let (heard, played) = play_normalized(2, 100, quiet, 960, flat, |_| Some(-6.0));
        played.expect("lecture");
        assert!((peak(&heard[..960]) - 0.1 * 10f32.powf(-0.3)).abs() < 1e-6, "{}", peak(&heard[..960]));
        assert_eq!(heard.len(), 20 * 960 * 2);
    }

    #[test]
    fn given_a_boost_of_a_quiet_sound_when_playing_then_it_is_heard_louder() {
        let (heard, played) = play_normalized(2, 100, quiet, 960, flat, |_| Some(6.0));
        played.expect("lecture");
        let settled = peak(&heard[heard.len() / 2..]);
        assert!((0.18..=0.22).contains(&settled), "crête : {settled}");
    }

    #[test]
    fn given_a_boost_that_passes_full_scale_when_playing_then_the_limiter_holds_the_ceiling() {
        let loud = |n: i64| if n % 96 < 48 { 0.9 } else { -0.9 };
        let (heard, played) = play_normalized(2, 100, loud, 960, flat, |_| Some(12.0));
        played.expect("lecture");
        assert!(peak(&heard) <= 0.892, "crête : {}", peak(&heard));
        assert!(peak(&heard) > 0.6, "crête : {}", peak(&heard));
    }

    #[test]
    fn given_a_broken_sound_when_a_boost_applies_then_a_low_volume_stays_low() {
        for channels in [1, 2] {
            // Dès le premier son, en cours de lecture, puis à la dernière trame.
            for (from, last_frames) in [(0, 960), (5, 960), (19, 100)] {
                let (heard, played) =
                    play_normalized(channels, 10, broken, last_frames, flat, |n| (n >= from).then_some(12.0));
                played.expect("lecture");
                assert!(peak(&heard) <= 0.2, "{channels} voies, depuis {from} : {}", peak(&heard));
            }
        }
    }

    #[test]
    fn given_a_broken_sound_when_a_cut_applies_then_a_low_volume_stays_low() {
        let (heard, played) = play_normalized(2, 10, broken, 960, flat, |_| Some(-15.0));
        played.expect("lecture");
        assert!(peak(&heard) <= 0.2, "crête : {}", peak(&heard));
    }

    #[test]
    fn given_a_gain_when_the_speed_changes_then_the_gain_does_not_move() {
        let peer = MockAudioPeer::new([]);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.set_normalization_gain_db(-6.0);
        pipeline.set_rate(150);
        assert_eq!(pipeline.normalization.current_db(), -6.0);
    }

    #[test]
    fn given_a_gain_when_reset_for_new_track_then_it_returns_to_zero_immediately() {
        let peer = MockAudioPeer::new([]);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.set_normalization_gain_db(12.0);
        assert_eq!(pipeline.normalization.current_db(), 12.0);
        pipeline.reset_normalization();
        assert_eq!(pipeline.normalization.current_db(), 0.0);
        assert!(!pipeline.normalization.may_boost());
        // Avant le premier son de la nouvelle piste, un nouveau gain s'applique immédiatement.
        pipeline.set_normalization_gain_db(-4.0);
        assert_eq!(pipeline.normalization.current_db(), -4.0);
    }

    /// Rampe d'engagement comprise : même référence, sans aucune borne, que pour l'essai suivant.
    #[test]
    fn given_a_normal_sound_when_night_mode_starts_while_playing_then_nothing_changes() {
        const PEAKS: [f32; 8] = [1.0, -1.0, 0.9, -0.5, 0.123, -0.9, 0.3, -0.0];
        let wave = |n: i64| PEAKS[n as usize % 8];
        let (heard, played) = play_wave(2, 10, wave, 960, |n| equalized([0; 5], n >= 10));
        played.expect("lecture");

        let mut night = NightCompressor::new(48_000, 2).expect("nuit");
        night.set_strength(AudioProcessing::default().night_strength);
        let mut limiter = TruePeakLimiter::new(48_000, 2).expect("limiteur");
        let (mut expected, mut limited) = (Vec::new(), Vec::new());
        for block in 0..20 {
            let mut stereo: Vec<f32> = (block * 960..(block + 1) * 960).flat_map(|n| [wave(n), wave(n)]).collect();
            night.set_enabled(block >= 10);
            night.process_in_place(&mut stereo).expect("nuit");
            if block < 10 {
                expected.extend(stereo.iter().map(|s| s * 0.1));
                continue;
            }
            if block == 10 {
                limiter.engage_from_bypass();
            }
            limiter.process_interleaved(&stereo, &mut limited).expect("limiteur");
            expected.extend(limited.iter().map(|s| s * 0.1));
        }
        limiter.flush_interleaved(&mut limited);
        expected.extend(limited.iter().map(|s| s * 0.1));
        let bits = |samples: &[f32]| samples.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
        assert!(bits(&heard) == bits(&expected));
    }

    /// Les étages existants, appelés à la main sans aucune borne, donnent exactement le son entendu.
    #[test]
    fn given_5_1_night_mode_or_equalizer_when_the_sound_is_broken_then_nothing_changes() {
        let cases = [(6, [0; 5], false), (2, [0; 5], true), (2, CUT_MIDS, false), (1, CUT_MIDS, true)];
        for (channels, gains, night_mode) in cases {
            let processing = equalized(gains, night_mode);
            let (heard, played) = play_wave(channels, 10, broken, 960, |_| processing);
            played.expect("lecture");

            let mut equalizer = Equalizer::new(48_000, 2).expect("égaliseur");
            equalizer.set_source_rate(48_000);
            equalizer.set_gains(gains.map(f32::from));
            let mut night = NightCompressor::new(48_000, 2).expect("nuit");
            night.set_enabled(night_mode);
            night.set_strength(processing.night_strength);
            let mut limiter = TruePeakLimiter::new(48_000, 2).expect("limiteur");
            let (mut expected, mut stereo, mut limited) = (Vec::new(), Vec::new(), Vec::new());
            for block in 0..20 {
                let input: Vec<f32> = (block * 960..(block + 1) * 960)
                    .flat_map(|n| std::iter::repeat_n(broken(n), usize::from(channels)))
                    .collect();
                if channels > 2 {
                    let mut downmixer = Downmixer::with_center_boost_db(channels, 0.0).expect("mixage");
                    downmixer.process_interleaved_unclipped_mut(&input, &mut stereo).expect("mixage");
                } else {
                    adapt_channels(&input, channels, 2, &mut stereo).expect("voies");
                }
                equalizer.process_in_place(&mut stereo).expect("égaliseur");
                night.process_in_place(&mut stereo).expect("nuit");
                limiter.process_interleaved(&stereo, &mut limited).expect("limiteur");
                expected.extend(limited.iter().map(|s| s * 0.1));
            }
            limiter.flush_interleaved(&mut limited);
            expected.extend(limited.iter().map(|s| s * 0.1));
            let bits = |samples: &[f32]| samples.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
            assert!(bits(&heard) == bits(&expected), "{channels} voies, {gains:?}, nuit {night_mode}");
        }
    }

    #[test]
    fn given_a_nan_or_infinite_sample_when_playing_then_the_block_is_still_refused() {
        let waves: [fn(i64) -> f32; 3] = [|_| f32::NAN, |_| f32::INFINITY, |_| f32::NEG_INFINITY];
        for wave in waves {
            let (heard, played) = play_wave(2, 10, wave, 960, |_| AudioProcessing::default());
            assert_eq!(played, Err(ErrorKind::AudioStopped));
            assert!(heard.is_empty());
        }
    }

    /// Anneau multicanal : le même 440 Hz sur toutes les voies, assez fort pour que le mixage approche le plafond.
    struct SurroundRing(MockRing);

    impl AudioRing for SurroundRing {
        fn accept_init(&mut self, ring: &AudioRingInit, expected: u64) -> Result<PcmFormat, RingError> {
            self.0.accept_init(ring, expected)
        }

        fn read_block<'a>(
            &mut self,
            _offset_bytes: u32,
            frames: u32,
            pts_us: i64,
            out: &'a mut Vec<f32>,
        ) -> Result<ValidatedPcmBlock<'a>, RingError> {
            let format = self.0.format.expect("init");
            let first = pts_us * 48 / 1_000;
            out.clear();
            out.extend((0..i64::from(frames)).flat_map(|n| {
                let value = (0.3 * (std::f64::consts::TAU * 440.0 * (first + n) as f64 / 48_000.0).sin()) as f32;
                std::iter::repeat_n(value, usize::from(format.channels()))
            }));
            ValidatedPcmBlock::validate(format, out.as_slice()).map_err(|_| RingError::OutOfBounds)
        }

        fn reset_pts(&mut self) {}
    }

    /// Joue 30 blocs de 20 ms à `channels` voies vers une sortie stéréo et rend les deux voies entendues.
    fn play_surround(channels: u8, gains: [i8; 5]) -> Vec<f32> {
        let captured = Arc::new(Mutex::new(Vec::new()));
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(&captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        let init = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: 256 * 1024,
            sample_rate: 48_000,
            channels,
            decoder: "test".to_string(),
        }));
        let events = std::iter::once(init).chain((0..30).map(|n| block_ready(1, 0, 960, i64::from(n) * 20_000)));
        let peer = OneByOne(MockAudioPeer::new(events), false);
        let mut pipeline = AudioPipeline::from_parts(peer, SurroundRing(MockRing::new()), 42, open, 0, false);
        pipeline.set_processing(equalized(gains, false));
        let file = dummy_file();
        for _ in 0..31 {
            pipeline.poll(&file).expect("bloc");
        }
        assert!(pipeline.limiter_engaged, "{channels} voies : le limiteur reste engagé");
        let heard = captured.lock().expect("capture");
        heard.clone()
    }

    #[test]
    fn given_5_1_and_7_1_sound_when_equalized_then_the_cut_is_heard_and_the_peak_stays_bounded() {
        for channels in [6, 8] {
            let flat = play_surround(channels, [0; 5]);
            let cut = play_surround(channels, CUT_MIDS);
            let boosted = play_surround(channels, [12; 5]);
            assert_eq!(cut.len(), flat.len(), "{channels} voies");
            assert_eq!(boosted.len(), flat.len(), "{channels} voies");
            let tail = flat.len() / 2;
            assert!(peak(&cut[tail..]) < 0.5 * peak(&flat[tail..]), "{channels} voies : {}", peak(&cut[tail..]));
            for heard in [&flat, &cut, &boosted] {
                // -1 dBTP ; l'échantillon ne dépasse pas ce plafond.
                assert!(heard.iter().all(|s| s.is_finite() && s.abs() <= 0.892), "{channels} voies : {}", peak(heard));
            }
        }
    }

    fn recording_like_pipeline(
        captured: &Arc<Mutex<Vec<f32>>>,
    ) -> AudioPipeline<MockAudioPeer, MockRing, CaptureOutput> {
        CAPTURED.with(|c| *c.borrow_mut() = Arc::clone(captured));
        let open: fn() -> Result<CaptureOutput, AudioOutputError> =
            || Ok(CaptureOutput(CAPTURED.with(|c| Arc::clone(&c.borrow()))));
        AudioPipeline::from_parts(MockAudioPeer::new([ring_init(1)]), MockRing::new(), 42, open, 0, false)
    }

    fn frequency_hz(signal: &[f32]) -> f64 {
        let crossings: Vec<usize> = (1..signal.len()).filter(|&n| signal[n - 1] < 0.0 && signal[n] >= 0.0).collect();
        (crossings.len() - 1) as f64 * 48_000.0 / (crossings[crossings.len() - 1] - crossings[0]) as f64
    }

    /// CS24 : la durée suit la vitesse à 5 % près, la hauteur reste à 440 Hz à 2 % près.
    #[test]
    fn given_a_rate_from_0_5_to_2_when_playing_then_duration_follows_and_pitch_stays() {
        for rate in [50, 100, 150, 200] {
            let heard = play_blocks(250, |_| rate);
            let expected = 250 * 960 * 100 / rate as usize;
            assert!(heard.len().abs_diff(expected) * 20 <= expected, "{rate} : {} au lieu de {expected}", heard.len());
            let measured = frequency_hz(&heard[960..heard.len() - 960]);
            assert!((measured - 440.0).abs() <= 8.8, "{rate} : {measured} Hz");
        }
    }

    /// CS26 : une rafale de changements de vitesse ne fait ni panique ni son invalide.
    #[test]
    fn given_a_burst_of_rate_changes_when_playing_then_no_panic_and_only_finite_samples() {
        let heard = play_blocks(600, |n| [25, 50, 400, 100, 200, 0, -5, 10_000][n as usize % 8]);
        assert!(!heard.is_empty() && heard.iter().all(|s| s.is_finite() && s.abs() <= 0.6));
    }

    #[test]
    fn given_double_speed_when_output_consumes_frames_then_the_clock_advances_twice_as_fast() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let events = [ring_init(1), block_ready(1, 0, 960, 1_000_000), block_ready(1, 0, 960, 1_020_000)];
        let mut pipeline = clock_pipeline(events, open_clock_output);
        pipeline.set_rate(200);
        assert_eq!(AudioControl::rate_percent(&pipeline), 200);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.clock_position_us(), Some(1_000_000));
        state.frames_played.store(1_000 + 2_400, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(1_100_000), "50 ms entendus valent 100 ms de film");
    }

    /// Fin du film en accéléré : la piste finie, l'horloge le dit comme à 1x.
    #[test]
    fn given_eos_at_double_speed_when_output_is_drained_then_the_clock_is_finished() {
        let state = install_clock_output();
        let events = [
            ring_init(1),
            block_ready(1, 0, 960, 0),
            block_ready(1, 0, 960, 20_000),
            ChildEvent::Message(Message::Eos { epoch: 1 }),
        ];
        let mut pipeline = clock_pipeline(events, open_clock_output);
        pipeline.set_rate(200);
        let file = dummy_file();
        for _ in 0..3 {
            pipeline.poll(&file).expect("poll");
        }
        assert_eq!(state.queued_samples.load(Ordering::Acquire), 0);
        assert!(pipeline.clock_finished());
    }

    /// GIVEN le pipeline audio en pause qui retient un bloc PCM
    /// WHEN le fils audio plante (`Failed`)
    /// THEN `poll` lit tout de suite l'événement IPC et retourne `AudioStopped` sans attendre la reprise.
    #[test]
    fn given_paused_audio_holding_block_when_child_crashes_then_poll_reports_audio_stopped_immediately() {
        MOCK_SATURATED.with(|c| c.set(false));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::new(Mutex::new(0)));
        let file = dummy_file();
        let peer = MockAudioPeer::new([
            ChildEvent::Message(Message::Hello { role: Role::Audio }),
            ring_init(1),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }),
            ChildEvent::Failed(Failure::Exited(9)),
        ]);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, true);
        let res = pipeline.poll(&file);
        assert_eq!(res, Err(ErrorKind::AudioStopped));
    }

    /// GIVEN une sortie WASAPI saturée (`push_interleaved` == 0) qui retient un bloc PCM
    /// WHEN le fils audio plante (`Failed`)
    /// THEN `poll` lit tout de suite l'événement IPC et retourne `AudioStopped`.
    #[test]
    fn given_saturated_output_when_child_crashes_then_poll_reports_audio_stopped_immediately() {
        MOCK_SATURATED.with(|c| c.set(true));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::new(Mutex::new(0)));
        let file = dummy_file();
        let peer = MockAudioPeer::new([
            ChildEvent::Message(Message::Hello { role: Role::Audio }),
            ring_init(1),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }),
            ChildEvent::Failed(Failure::Exited(9)),
        ]);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        let res = pipeline.poll(&file);
        assert_eq!(res, Err(ErrorKind::AudioStopped));
    }

    fn track_reply(epoch: u32, track_id: u32, code: Option<ErrorCode>, rate: u32, channels: u8) -> ChildEvent {
        ChildEvent::Message(Message::AudioTrackReply { epoch, track_id, code, sample_rate: rate, channels })
    }

    type MockPipeline = AudioPipeline<MockAudioPeer, MockRing, MockOutput>;

    fn started_pipeline() -> (MockPipeline, Arc<Mutex<Vec<Message>>>, File) {
        MOCK_SATURATED.with(|c| c.set(false));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::new(Mutex::new(0)));
        let file = dummy_file();
        let peer = MockAudioPeer::new([ChildEvent::Message(Message::Hello { role: Role::Audio }), ring_init(1)]);
        let sent = Arc::clone(&peer.sent);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.poll(&file).expect("poll initial");
        (pipeline, sent, file)
    }

    /// M.1 GIVEN la lecture WHEN la piste 3 est choisie THEN `SelectAudioTrack` part, et la réponse positive fait adopter
    /// le nouveau format du tampon (mono 44,1 kHz) ; l'issue est rendue une seule fois.
    #[test]
    fn given_a_track_switch_when_the_child_agrees_then_the_new_format_is_adopted() {
        let (mut pipeline, sent, file) = started_pipeline();
        pipeline.select_track(3);
        assert!(sent.lock().expect("sent").contains(&Message::SelectAudioTrack { epoch: 1, track_id: 3 }));
        assert_eq!(pipeline.take_track_result(), None, "pas d'issue avant la réponse");
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Ok(3)));
        assert_eq!(pipeline.take_track_result(), None);
        let format = pipeline.input_format.expect("format");
        assert_eq!((format.sample_rate(), format.channels()), (44_100, 1));
    }

    /// 4.4 GIVEN un refus du fils WHEN la réponse arrive THEN l'issue est un avis typé et le format ne change pas.
    #[test]
    fn given_a_track_switch_when_the_child_refuses_then_a_typed_error_and_the_format_is_unchanged() {
        let (mut pipeline, _sent, file) = started_pipeline();
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 3, Some(ErrorCode::UnsupportedAudio), 0, 0));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Err(ErrorKind::UnsupportedAudio)));
        let format = pipeline.input_format.expect("format");
        assert_eq!((format.sample_rate(), format.channels()), (48_000, 2));
    }

    /// Hostile : réponse pour une autre piste, d'une autre époque ou sans demande, ou deuxième demande en vol : rien
    /// n'est adopté, le pipeline continue.
    #[test]
    fn given_unexpected_track_replies_when_polled_then_they_are_ignored() {
        let (mut pipeline, _sent, file) = started_pipeline();
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("réponse sans demande");
        assert_eq!(pipeline.take_track_result(), None);
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 9, None, 44_100, 1));
        pipeline.child.events.push_back(track_reply(7, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("réponses étrangères");
        assert_eq!(pipeline.take_track_result(), None);
        assert_eq!(pipeline.input_format.expect("format").channels(), 2);
        pipeline.select_track(4);
        assert_eq!(pipeline.take_track_result(), Some(Err(ErrorKind::AudioStopped)), "une bascule à la fois");
        // Format de réponse invalide (3 canaux) : arrêt typé, jamais de lecture de travers.
        pipeline.child.events.push_back(track_reply(1, 3, None, 48_000, 3));
        assert_eq!(pipeline.poll(&file), Ok(()));
        assert_eq!(pipeline.take_track_result(), Some(Err(ErrorKind::UnsupportedAudio)));
    }

    /// Un fils réel : il ne décode le bloc suivant qu'une fois le précédent rendu, donc il n'est jamais prêt tout de suite.
    struct OneBlockAtATimePeer {
        inner: MockAudioPeer,
        is_block_due: bool,
    }

    impl AudioPeer for OneBlockAtATimePeer {
        fn next_event(&mut self, wait: Duration) -> Option<ChildEvent> {
            if let Some(event) = self.inner.next_event(wait) {
                return Some(event);
            }
            if !std::mem::take(&mut self.is_block_due) || wait.is_zero() {
                return None;
            }
            Some(ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }))
        }

        fn open(&mut self, file: &File, epoch: u32, start_us: i64) -> Result<(), SendError> {
            self.inner.open(file, epoch, start_us)
        }

        fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
            self.inner.seek(epoch, mode, target_us)
        }

        fn send(&mut self, message: Message) -> Result<(), SendError> {
            self.is_block_due = matches!(message, Message::AudioBlockRelease { .. });
            self.inner.send(message)
        }

        fn stop(&mut self) {
            self.inner.stop();
        }
    }

    /// GIVEN un fils qui répond aussitôt le bloc rendu WHEN le fil audio passe une fois THEN il prend plusieurs blocs : un
    /// seul par passage viderait la sortie dès que son attente de 5 ms en dure plus de 20 (machine lente, PR #311).
    #[test]
    fn given_a_child_sending_one_block_at_a_time_when_polled_once_then_several_blocks_are_taken() {
        MOCK_SATURATED.with(|c| c.set(false));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::new(Mutex::new(0)));
        let block = Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 };
        let start =
            [ChildEvent::Message(Message::Hello { role: Role::Audio }), ring_init(1), ChildEvent::Message(block)];
        let peer = OneBlockAtATimePeer { inner: MockAudioPeer::new(start), is_block_due: false };
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.poll(&dummy_file()).expect("poll");
        assert!(pipeline.blocks_received() >= 4, "{} bloc(s) en un passage", pipeline.blocks_received());
    }

    /// GIVEN la pause et un bloc retenu WHEN la piste 1 est jouée THEN seul le format entrant change ici (`MockRing` n'a
    /// pas de capacité) : la sélection avant la fin de l'initialisation est refusée tout de suite.
    #[test]
    fn given_a_track_switch_before_the_ring_is_ready_when_requested_then_it_is_refused_at_once() {
        let peer = MockAudioPeer::new([]);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.select_track(3);
        assert_eq!(pipeline.take_track_result(), Some(Err(ErrorKind::AudioStopped)));
    }

    /// Revue #236 GIVEN une bascule réussie alors que le principal tient un bloc (pause) WHEN la réponse arrive THEN le bloc
    /// est rendu au fils (sans quoi il attend sa libération pour toujours).
    #[test]
    fn given_a_track_switch_with_a_held_block_when_the_child_agrees_then_the_block_is_released() {
        MOCK_SATURATED.with(|c| c.set(false));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::new(Mutex::new(0)));
        let file = dummy_file();
        let peer = MockAudioPeer::new([
            ChildEvent::Message(Message::Hello { role: Role::Audio }),
            ring_init(1),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 0 }),
        ]);
        let sent = Arc::clone(&peer.sent);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, true);
        pipeline.poll(&file).expect("poll");
        assert!(pipeline.pending_release.is_some(), "bloc tenu en pause");
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Ok(3)));
        assert!(pipeline.pending_release.is_none());
        assert!(
            sent.lock().expect("sent").contains(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 }),
            "le bloc de l'ancienne piste doit être rendu"
        );
    }

    /// Revue #236 GIVEN une sélection puis un seek en vol WHEN la réponse d'avant le saut arrive THEN elle est prise en
    /// compte (format adopté, bascule terminée) et une nouvelle sélection reste possible.
    #[test]
    fn given_a_seek_in_flight_during_a_track_switch_when_the_old_reply_arrives_then_it_still_completes() {
        let (mut pipeline, _sent, file) = started_pipeline();
        pipeline.select_track(3);
        pipeline.seek(5_000_000).expect("seek");
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Ok(3)));
        assert_eq!(pipeline.input_format.expect("format").channels(), 1);
        pipeline.select_track(4);
        assert_eq!(pipeline.take_track_result(), None, "nouvelle demande acceptée, pas de refus immédiat");
    }

    /// Un pipeline qui joue : bloc au PTS 10 s, dont 50 ms sont sortis du haut-parleur.
    fn playing_at_ten_seconds() -> (AudioPipeline<MockAudioPeer, MockRing, ClockOutput>, File) {
        let state = install_clock_output();
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 10_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        state.frames_played.store(2_400, Ordering::Release);
        (pipeline, file)
    }

    fn sought(pipeline: &AudioPipeline<MockAudioPeer, MockRing, ClockOutput>) -> Vec<(u32, i64)> {
        pipeline.child.seeks.lock().expect("seeks").iter().map(|&(epoch, _, target)| (epoch, target)).collect()
    }

    /// Le fils a décodé plus loin que ce qu'on entend : la nouvelle piste est ramenée à la position entendue, sinon
    /// l'horloge saute en avant et l'image avec elle.
    #[test]
    fn given_a_track_switch_while_playing_when_the_child_agrees_then_the_sound_restarts_where_it_was_heard() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Ok(3)));
        assert_eq!(sought(&pipeline), [(2, 10_050_000)]);
    }

    /// Son fini avant l'image (piste courte) : la position entendue est derrière elle, la nouvelle piste part de l'image.
    #[test]
    fn given_the_sound_over_before_the_picture_when_switching_then_the_new_track_starts_at_the_picture() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        pipeline.child.events.push_back(ChildEvent::Message(Message::Eos { epoch: 1 }));
        for _ in 0..3 {
            pipeline.poll(&file).expect("poll");
        }
        assert!(pipeline.clock_finished(), "son fini");
        AudioControl::select_track_at(&mut pipeline, 3, 23_000_000);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.take_track_result(), Some(Ok(3)));
        assert_eq!(sought(&pipeline), [(2, 23_000_000)]);
        assert!(!pipeline.is_eos());
    }

    /// Reprise au-delà de la fin de la piste : aucun bloc, aucune horloge. La nouvelle piste part de l'image.
    #[test]
    fn given_a_track_that_never_sounded_when_switching_then_the_new_track_starts_at_the_picture() {
        let mut pipeline =
            clock_pipeline([ring_init(1), ChildEvent::Message(Message::Eos { epoch: 1 })], open_clock_output);
        let _state = install_clock_output();
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert!(AudioControl::has_ended(&pipeline));
        AudioControl::select_track_at(&mut pipeline, 3, 30_000_000);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(sought(&pipeline), [(2, 30_000_000)]);
    }

    /// Le son joue : c'est la position entendue qui compte, pas celle de l'image donnée avec la demande.
    #[test]
    fn given_the_sound_playing_when_switching_with_a_picture_position_then_the_heard_position_wins() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        AudioControl::select_track_at(&mut pipeline, 3, 23_000_000);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(sought(&pipeline), [(2, 10_050_000)]);
    }

    /// Un saut demandé avant la réponse place la piste : la position de l'image d'avant le saut est oubliée.
    #[test]
    fn given_a_seek_after_a_switch_request_when_the_reply_arrives_then_the_old_picture_position_is_forgotten() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        AudioControl::select_track_at(&mut pipeline, 3, 23_000_000);
        pipeline.seek(5_000_000).expect("seek");
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        // Un saut à la fois : un second saut ne partirait qu'au premier bloc du premier.
        pipeline.child.events.push_back(block_ready(2, 0, 480, 5_000_000));
        pipeline.poll(&file).expect("poll");
        assert_eq!(sought(&pipeline), [(2, 5_000_000)]);
    }

    /// La nouvelle piste n'est pas « déjà finie » parce que l'ancienne l'était, même sans position où la placer.
    #[test]
    fn given_an_ended_track_without_position_when_switching_then_the_new_track_is_not_ended() {
        let mut pipeline =
            clock_pipeline([ring_init(1), ChildEvent::Message(Message::Eos { epoch: 1 })], open_clock_output);
        let _state = install_clock_output();
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert!(pipeline.has_ended());
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert!(!pipeline.has_ended());
    }

    /// Un saut relance la lecture : le moteur ne doit plus voir la fin d'avant, sans attendre le fil audio.
    #[test]
    fn given_an_ended_sound_when_the_engine_seeks_then_it_is_no_longer_ended_at_once() {
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        let (_notice_tx, notice_rx) = mpsc::channel();
        let mut thread = AudioThread {
            cmd_tx,
            notice_rx,
            stop_gate: Arc::new(StopGate::default()),
            finished_flag: Arc::new(AtomicBool::new(false)),
            telemetry: AudioThreadTelemetry::new(),
            rate_percent: 100,
        };
        thread.telemetry.ended.store(true, Ordering::Release);
        assert!(AudioControl::has_ended(&thread));
        AudioControl::seek(&mut thread, 5_000_000).expect("seek");
        assert!(!AudioControl::has_ended(&thread));
    }

    /// Piste refusée : rien ne bouge.
    #[test]
    fn given_a_track_switch_while_playing_when_the_child_refuses_then_the_sound_is_not_moved() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        pipeline.select_track(3);
        pipeline.child.events.push_back(track_reply(1, 3, Some(ErrorCode::UnsupportedAudio), 0, 0));
        pipeline.poll(&file).expect("poll");
        assert_eq!(sought(&pipeline), []);
    }

    /// Un saut demandé entre la bascule et sa réponse l'emporte : pas de second saut vers l'ancienne position.
    #[test]
    fn given_a_seek_during_a_track_switch_when_the_reply_arrives_then_the_seek_target_is_kept() {
        let (mut pipeline, file) = playing_at_ten_seconds();
        pipeline.select_track(3);
        pipeline.seek(5_000_000).expect("seek");
        pipeline.child.events.push_back(track_reply(1, 3, None, 44_100, 1));
        pipeline.poll(&file).expect("poll");
        assert_eq!(sought(&pipeline), [(2, 5_000_000)]);
    }

    /// GIVEN un seek vers l'époque 2
    /// WHEN un bloc `AudioBlockReady` de l'ancienne époque 1 arrive avant celui de l'époque 2
    /// THEN le bloc périmé est écarté (jamais joué ni libéré) et seul le bloc d'époque 2 est joué et libéré.
    #[test]
    fn given_seek_to_new_epoch_when_stale_block_arrives_then_it_is_discarded_and_not_released() {
        MOCK_SATURATED.with(|c| c.set(false));
        let pushed = Arc::new(Mutex::new(0usize));
        MOCK_PUSHED.with(|c| *c.borrow_mut() = Arc::clone(&pushed));
        let file = dummy_file();
        let peer = MockAudioPeer::new([ChildEvent::Message(Message::Hello { role: Role::Audio }), ring_init(1)]);
        let sent = Arc::clone(&peer.sent);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        pipeline.poll(&file).expect("init");
        pipeline.seek(500_000).expect("seek vers époque 2");

        pipeline.child.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
            epoch: 1,
            offset_bytes: 0,
            frames: 960,
            pts_us: 0,
        }));
        pipeline.child.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
            epoch: 2,
            offset_bytes: 7680,
            frames: 960,
            pts_us: 500_000,
        }));

        pipeline.poll(&file).expect("poll après seek");
        assert_eq!(pipeline.blocks_received(), 1, "seul le bloc de l'époque 2 doit être accepté");
        assert_eq!(*pushed.lock().expect("pushed"), 960 * 2, "le bloc périmé ne doit pas être poussé");
        let sent_msgs = sent.lock().expect("sent");
        assert_eq!(
            *sent_msgs,
            vec![Message::AudioBlockRelease { epoch: 2, offset_bytes: 7680, frames: 960 }],
            "seul le bloc d'époque 2 doit être libéré"
        );
    }

    /// GIVEN un fils audio dont l'arrêt après erreur IPC bloque 250 ms
    /// WHEN le moteur sonde `AudioThread::poll`
    /// THEN l'appel revient immédiatement (< 50 ms) sans bloquer le fil moteur, puis remonte `AudioStopped`.
    #[test]
    fn given_slow_audio_failure_when_polled_via_audio_thread_then_engine_thread_is_not_blocked() {
        struct SlowFailPeer {
            sent_fail: bool,
        }
        impl AudioPeer for SlowFailPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                if self.sent_fail {
                    return None;
                }
                self.sent_fail = true;
                thread::sleep(Duration::from_millis(250));
                Some(ChildEvent::Failed(Failure::Lost))
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {}
        }

        let file = dummy_file();
        let mut driver = AudioThread::spawn_from_parts(
            SlowFailPeer { sent_fail: false },
            MockRing::new(),
            42,
            open_mock_output,
            file.try_clone().expect("clone"),
            0,
            false,
        )
        .expect("spawn audio thread");

        let start = std::time::Instant::now();
        assert_eq!(driver.poll(&file), Ok(()));
        assert!(start.elapsed() < Duration::from_millis(50), "poll ne doit pas bloquer : {:?}", start.elapsed());

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while std::time::Instant::now() < deadline {
            if let Err(kind) = driver.poll(&file) {
                got = Some(kind);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, Some(ErrorKind::AudioStopped));
    }

    /// GIVEN un fils audio qui ne répond pas à `Stop` (`child.stop()` bloque)
    /// WHEN le moteur ferme ce média puis en ouvre un autre
    /// THEN la fermeture et l'ouverture du nouveau média rendent la main vite sans bloquer le moteur,
    ///      et l'arrêt du premier fils reste déclenché en arrière-plan.
    #[test]
    fn given_unresponsive_audio_stop_when_closed_and_replaced_then_engine_returns_fast_and_stops_child() {
        struct HangingStopPeer {
            stop_started: mpsc::Sender<()>,
            release_stop: mpsc::Receiver<()>,
        }
        impl AudioPeer for HangingStopPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                None
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {
                let _ = self.stop_started.send(());
                let _ = self.release_stop.recv_timeout(Duration::from_secs(2));
            }
        }

        let file = dummy_file();
        let (stop_started_tx, stop_started_rx) = mpsc::channel();
        let (release_stop_tx, release_stop_rx) = mpsc::channel();

        let mut first = AudioThread::spawn_from_parts(
            HangingStopPeer { stop_started: stop_started_tx, release_stop: release_stop_rx },
            MockRing::new(),
            42,
            open_mock_output,
            file.try_clone().expect("clone"),
            0,
            false,
        )
        .expect("spawn premier fil audio");
        assert_eq!(first.poll(&file), Ok(()));

        let start = std::time::Instant::now();
        drop(first);
        let mut second = AudioThread::spawn_from_parts(
            MockAudioPeer::new([ChildEvent::Message(Message::Hello { role: Role::Audio }), ring_init(1)]),
            MockRing::new(),
            42,
            open_mock_output,
            file.try_clone().expect("clone"),
            0,
            false,
        )
        .expect("spawn second fil audio");
        assert_eq!(second.poll(&file), Ok(()));
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "fermer et remplacer le média ne doit pas bloquer le moteur : {:?}",
            start.elapsed()
        );

        assert_eq!(
            stop_started_rx.recv_timeout(Duration::from_millis(500)),
            Ok(()),
            "l'arrêt du premier fils doit rester déclenché en arrière-plan"
        );
        let _ = release_stop_tx.send(());
    }

    /// GIVEN un fils audio dont l'envoi de `Hello` échoue et dont l'arrêt bloque 250 ms
    /// WHEN le moteur lance `AudioThread`
    /// THEN l'ouverture rend la main vite (< 100 ms), l'arrêt s'exécute en arrière-plan et l'erreur remonte au `poll`.
    #[test]
    fn given_hello_failure_blocking_stop_when_audio_thread_spawned_then_open_returns_fast() {
        let file = dummy_file();
        let (stop_done_tx, stop_done_rx) = mpsc::channel();
        let start = std::time::Instant::now();
        let mut driver = AudioThread::spawn_with_starter(
            file.try_clone().expect("clone"),
            0,
            false,
            open_mock_output,
            move || -> Result<(MockAudioPeer, MockRing, u64), ErrorKind> {
                thread::sleep(Duration::from_millis(250));
                let _ = stop_done_tx.send(());
                Err(ErrorKind::AudioStopped)
            },
        )
        .expect("ouverture AudioThread");
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "l'ouverture ne doit pas attendre l'arrêt du fils en cas d'échec Hello : {:?}",
            start.elapsed()
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while std::time::Instant::now() < deadline {
            if let Err(kind) = driver.poll(&file) {
                got = Some(kind);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(got, Some(ErrorKind::AudioStopped));
        assert_eq!(stop_done_rx.recv_timeout(Duration::from_millis(500)), Ok(()));
    }

    /// GIVEN un fil audio actif avec des commandes déjà empilées (`Seek`)
    /// WHEN `AudioThread` est abandonné (`drop`)
    /// THEN l'arrêt coupe le signal immédiatement (hors file), court-circuite les `Seek` en attente et arrête le fils.
    #[test]
    fn given_queued_commands_when_audio_thread_dropped_then_stop_preempts_queue_and_signals_immediately() {
        struct GatePeer {
            entered_poll: Option<mpsc::Sender<()>>,
            release_poll: mpsc::Receiver<()>,
            seeks: Arc<Mutex<Vec<(u32, SeekMode, i64)>>>,
            stopped: Arc<AtomicBool>,
        }
        impl AudioPeer for GatePeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                if let Some(tx) = self.entered_poll.take() {
                    let _ = tx.send(());
                    let _ = self.release_poll.recv_timeout(Duration::from_secs(2));
                }
                None
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
                self.seeks.lock().expect("seeks").push((epoch, mode, target_us));
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        let file = dummy_file();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let seeks = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));

        let mut driver = AudioThread::spawn_from_parts(
            GatePeer {
                entered_poll: Some(entered_tx),
                release_poll: release_rx,
                seeks: Arc::clone(&seeks),
                stopped: Arc::clone(&stopped),
            },
            MockRing::new(),
            42,
            open_mock_output,
            file.try_clone().expect("clone"),
            0,
            false,
        )
        .expect("spawn audio thread");
        let stop_gate = driver.stop_gate();
        assert!(!stop_gate.is_stopped());

        // Attend que le fil audio soit bloqué dans `poll`.
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(()));

        // Empile plusieurs commandes avant `drop`.
        driver.seek(100_000).expect("seek 1");
        driver.seek(200_000).expect("seek 2");
        driver.set_paused(true);

        // `drop` doit signaler l'arrêt hors de la file immédiatement, avant même que `poll` ne sorte.
        drop(driver);
        assert!(stop_gate.is_stopped(), "la barrière d'arrêt doit être fermée immédiatement au drop");

        // Débloque `poll` : les commandes en file doivent être ignorées et le fils arrêté.
        let _ = release_tx.send(());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !stopped.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(stopped.load(Ordering::SeqCst), "le fils doit être arrêté");
        assert!(seeks.lock().expect("seeks").is_empty(), "les Seek en file ne doivent pas être exécutés après drop");
    }

    /// GIVEN un `AudioThread` en cours d'ouverture de sortie audio (avec un `Seek` en attente)
    /// WHEN `drop` est déclenché pendant l'ouverture (ou le démarrage `play`) de la sortie
    /// THEN aucune sortie ne reste active et aucun envoi (`open`/`seek`/`send`) ne part vers le fils.
    #[test]
    fn given_drop_during_output_open_then_no_active_output_and_no_child_send() {
        struct RecordingPeer {
            events: VecDeque<ChildEvent>,
            opens: Arc<Mutex<usize>>,
            seeks: Arc<Mutex<Vec<(u32, SeekMode, i64)>>>,
            sent: Arc<Mutex<Vec<Message>>>,
            stopped: Arc<AtomicBool>,
        }
        impl AudioPeer for RecordingPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.events.pop_front()
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                *self.opens.lock().expect("opens") += 1;
                Ok(())
            }
            fn seek(&mut self, epoch: u32, mode: SeekMode, target_us: i64) -> Result<(), SendError> {
                self.seeks.lock().expect("seeks").push((epoch, mode, target_us));
                Ok(())
            }
            fn send(&mut self, message: Message) -> Result<(), SendError> {
                self.sent.lock().expect("sent").push(message);
                Ok(())
            }
            fn stop(&mut self) {
                self.stopped.store(true, Ordering::SeqCst);
            }
        }

        struct TrackingOutput {
            active: Arc<AtomicBool>,
            play_calls: Arc<Mutex<usize>>,
            stop_calls: Arc<Mutex<usize>>,
            on_play: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
        }
        impl AudioOutput for TrackingOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                *self.play_calls.lock().expect("play_calls") += 1;
                self.active.store(true, Ordering::SeqCst);
                if let Some((entered_tx, release_rx)) = self.on_play.take() {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(2));
                }
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                self.active.store(false, Ordering::SeqCst);
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {
                *self.stop_calls.lock().expect("stop_calls") += 1;
                self.active.store(false, Ordering::SeqCst);
            }
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        // Cas 1 : drop pendant `open_output` qui réussit -> `drop` ne bloque pas sur `open_output`,
        // puis `output` est fermé aussitôt sans jamais avoir été joué, et aucun envoi ne part vers le fils.
        {
            let file = dummy_file();
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let opens = Arc::new(Mutex::new(0usize));
            let seeks = Arc::new(Mutex::new(Vec::new()));
            let sent = Arc::new(Mutex::new(Vec::new()));
            let stopped = Arc::new(AtomicBool::new(false));
            let output_active = Arc::new(AtomicBool::new(false));
            let play_calls = Arc::new(Mutex::new(0usize));
            let stop_calls = Arc::new(Mutex::new(0usize));
            let peer = RecordingPeer {
                events: VecDeque::from([ring_init(1)]),
                opens: Arc::clone(&opens),
                seeks: Arc::clone(&seeks),
                sent: Arc::clone(&sent),
                stopped: Arc::clone(&stopped),
            };
            let stop_gate = Arc::new(StopGate::new());
            let mut open_gate = Some((entered_tx, release_rx));
            let output_active_open = Arc::clone(&output_active);
            let play_calls_open = Arc::clone(&play_calls);
            let stop_calls_open = Arc::clone(&stop_calls);
            let mut driver = AudioThread::spawn_inner(
                file,
                0,
                false,
                stop_gate,
                Box::new(move || -> Result<TrackingOutput, AudioOutputError> {
                    if let Some((tx, rx)) = open_gate.take() {
                        let _ = tx.send(());
                        let _ = rx.recv_timeout(Duration::from_secs(2));
                    }
                    Ok(TrackingOutput {
                        active: Arc::clone(&output_active_open),
                        play_calls: Arc::clone(&play_calls_open),
                        stop_calls: Arc::clone(&stop_calls_open),
                        on_play: None,
                    })
                }),
                move || Ok((peer, MockRing::new(), 42)),
                100,
            )
            .expect("spawn cas 1");
            // Empile un Seek avant que `on_ring_init` ne termine : il devient `pending_seek` ou reste en file.
            driver.seek(123_000).expect("seek");
            assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(()));
            // `drop` doit rendre la main immédiatement pendant `open_output` (hors verrou).
            let drop_start = std::time::Instant::now();
            drop(driver);
            assert!(
                drop_start.elapsed() < Duration::from_millis(100),
                "drop ne doit pas bloquer sur open_output : {:?}",
                drop_start.elapsed()
            );
            let _ = release_tx.send(());

            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !stopped.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(stopped.load(Ordering::SeqCst), "cas 1 : fils arrêté");
            assert_eq!(*play_calls.lock().expect("play_calls"), 0, "cas 1 : aucun play() après drop pendant open");
            assert_eq!(
                *stop_calls.lock().expect("stop_calls"),
                1,
                "cas 1 : la sortie ouverte doit être fermée aussitôt"
            );
            assert!(!output_active.load(Ordering::SeqCst), "cas 1 : aucune sortie active");
            assert_eq!(*opens.lock().expect("opens"), 0, "cas 1 : aucun open envoyé au fils");
            assert!(seeks.lock().expect("seeks").is_empty(), "cas 1 : aucun seek envoyé au fils");
            assert!(sent.lock().expect("sent").is_empty(), "cas 1 : aucun message envoyé au fils");
        }

        // Cas 2 : drop concurrent d'un `play()` en cours -> `stop_gate.stop()` sérialise avec ce `play()`,
        // puis aucun `play()` ni `seek()` ni `open()` ne peut survenir après le retour de `stop()`.
        {
            let file = dummy_file();
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let opens = Arc::new(Mutex::new(0usize));
            let seeks = Arc::new(Mutex::new(Vec::new()));
            let sent = Arc::new(Mutex::new(Vec::new()));
            let stopped = Arc::new(AtomicBool::new(false));
            let output_active = Arc::new(AtomicBool::new(false));
            let play_calls = Arc::new(Mutex::new(0usize));
            let stop_calls = Arc::new(Mutex::new(0usize));

            let peer = RecordingPeer {
                events: VecDeque::from([ring_init(1)]),
                opens: Arc::clone(&opens),
                seeks: Arc::clone(&seeks),
                sent: Arc::clone(&sent),
                stopped: Arc::clone(&stopped),
            };
            let stop_gate = Arc::new(StopGate::new());
            let mut pipeline = AudioPipeline::from_parts_with_stop(
                peer,
                MockRing::new(),
                42,
                Box::new({
                    let output_active = Arc::clone(&output_active);
                    let play_calls = Arc::clone(&play_calls);
                    let stop_calls = Arc::clone(&stop_calls);
                    let mut play_gate = Some((entered_tx, release_rx));
                    move || {
                        Ok(TrackingOutput {
                            active: Arc::clone(&output_active),
                            play_calls: Arc::clone(&play_calls),
                            stop_calls: Arc::clone(&stop_calls),
                            on_play: play_gate.take(),
                        })
                    }
                }),
                0,
                false,
                Arc::clone(&stop_gate),
                100,
            );
            // Enregistre un `pending_seek` avant `AudioRingInit`.
            pipeline.seek(456_000).expect("pending seek");

            let file_for_thread = file.try_clone().expect("clone");
            let handle = thread::spawn(move || {
                let res = pipeline.poll(&file_for_thread);
                (res, pipeline)
            });

            assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(()));
            let stop_returned = Arc::new(AtomicBool::new(false));
            let stop_gate_stopper = Arc::clone(&stop_gate);
            let stop_returned_stopper = Arc::clone(&stop_returned);
            let stopper = thread::spawn(move || {
                stop_gate_stopper.stop();
                stop_returned_stopper.store(true, Ordering::Release);
            });
            // `stop()` ne bloque jamais sur `play()` : stopper rend la main immédiatement.
            stopper.join().expect("stopper cas 2");
            assert!(stop_returned.load(Ordering::Acquire), "cas 2 : stop() ne doit pas attendre play()");

            let _ = release_tx.send(());
            let (res, mut pipeline) = handle.join().expect("join cas 2");
            assert_eq!(res, Ok(()));
            assert!(
                !output_active.load(Ordering::Acquire),
                "cas 2 : la sortie doit être arrêtée dès le retour de play()"
            );
            assert_eq!(*opens.lock().expect("opens"), 0, "cas 2 : aucun open envoyé au fils");
            assert!(seeks.lock().expect("seeks").is_empty(), "cas 2 : le pending_seek ne doit pas partir après drop");
            assert!(sent.lock().expect("sent").is_empty(), "cas 2 : aucun message envoyé au fils");

            // Aucun appel ultérieur ne doit passer après le retour de `stop()`.
            let plays_before = *play_calls.lock().expect("play_calls");
            pipeline.set_paused(true);
            pipeline.set_paused(false);
            let _ = pipeline.seek(789_000);
            assert_eq!(*play_calls.lock().expect("play_calls"), plays_before, "cas 2 : aucun play() après stop");
            assert!(seeks.lock().expect("seeks").is_empty(), "cas 2 : aucun seek() après stop");
        }
    }

    /// GIVEN un `AudioPipeline` et un arrêt concurrent (`StopGate::stop`)
    /// WHEN `seek`, `open` (sur `Hello`) et `play` (sur `set_paused(false)`) courent contre `stop()`
    /// THEN aucun appel vers la sortie ou le fils ne peut s'exécuter après le retour de `stop()`.
    #[test]
    fn given_concurrent_drop_with_play_seek_or_open_then_no_call_after_drop() {
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        struct RacePeer {
            events: VecDeque<ChildEvent>,
            stop_returned: Arc<AtomicBool>,
            calls_after_stop: Arc<AtomicUsize>,
        }
        impl AudioPeer for RacePeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.events.pop_front()
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                if self.stop_returned.load(Ordering::Acquire) {
                    self.calls_after_stop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                if self.stop_returned.load(Ordering::Acquire) {
                    self.calls_after_stop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                if self.stop_returned.load(Ordering::Acquire) {
                    self.calls_after_stop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn stop(&mut self) {}
        }

        struct RaceOutput {
            stop_returned: Arc<AtomicBool>,
            calls_after_stop: Arc<AtomicUsize>,
        }
        impl AudioOutput for RaceOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                if self.stop_returned.load(Ordering::Acquire) {
                    self.calls_after_stop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        let file = dummy_file();
        for _ in 0..50 {
            let stop_gate = Arc::new(StopGate::new());
            let stop_returned = Arc::new(AtomicBool::new(false));
            let calls_after_stop = Arc::new(AtomicUsize::new(0));
            let peer = RacePeer {
                events: VecDeque::from([ring_init(1)]),
                stop_returned: Arc::clone(&stop_returned),
                calls_after_stop: Arc::clone(&calls_after_stop),
            };
            let out_stop_returned = Arc::clone(&stop_returned);
            let out_calls_after = Arc::clone(&calls_after_stop);
            let mut pipeline = AudioPipeline::from_parts_with_stop(
                peer,
                MockRing::new(),
                42,
                Box::new(move || {
                    Ok(RaceOutput {
                        stop_returned: Arc::clone(&out_stop_returned),
                        calls_after_stop: Arc::clone(&out_calls_after),
                    })
                }),
                0,
                true,
                Arc::clone(&stop_gate),
                100,
            );
            // Initialise `ring_ready` + `output` (en pause) avant la course.
            let _ = pipeline.poll(&file);
            pipeline.child.events.push_back(ChildEvent::Message(Message::Hello { role: Role::Audio }));

            let barrier = Arc::new(Barrier::new(2));
            let b_worker = Arc::clone(&barrier);
            let f_worker = file.try_clone().expect("clone");
            let worker = thread::spawn(move || {
                b_worker.wait();
                pipeline.set_paused(false);
                let _ = pipeline.seek(100_000);
                let _ = pipeline.poll(&f_worker);
                pipeline
            });

            barrier.wait();
            stop_gate.stop();
            stop_returned.store(true, Ordering::Release);
            let mut pipeline = worker.join().expect("worker");
            let in_flight = calls_after_stop.load(Ordering::Relaxed);
            assert!(in_flight <= 1, "au plus un appel déjà engagé avant stop() peut se terminer, observé {in_flight}");
            // Une fois le drapeau lu, aucun nouvel appel ne démarre.
            pipeline.set_paused(false);
            let _ = pipeline.seek(200_000);
            let _ = pipeline.poll(&file);
            assert_eq!(
                calls_after_stop.load(Ordering::Relaxed),
                in_flight,
                "aucun nouvel appel ne doit démarrer une fois le drapeau lu"
            );
        }
    }

    /// GIVEN un pair factice dont `send` dure 300 ms sous la barrière
    /// WHEN `AudioThread` est détruit pendant ce `send`
    /// THEN `Drop` rend la main en moins de 300 ms + marge et aucun `send`, `seek` ou `play` n'est enregistré après.
    #[test]
    fn given_peer_send_lasting_300ms_under_gate_when_drop_then_bounded_and_no_call_after() {
        use std::sync::atomic::AtomicUsize;

        struct SlowSendPeer {
            events: VecDeque<ChildEvent>,
            entered_tx: Option<mpsc::Sender<()>>,
            drop_returned: Arc<AtomicBool>,
            calls_after_drop: Arc<AtomicUsize>,
        }
        impl AudioPeer for SlowSendPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.events.pop_front()
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(tx) = self.entered_tx.take() {
                    let _ = tx.send(());
                    thread::sleep(Duration::from_millis(300));
                }
                Ok(())
            }
            fn stop(&mut self) {}
        }

        struct RecordingOutput {
            drop_returned: Arc<AtomicBool>,
            calls_after_drop: Arc<AtomicUsize>,
        }
        impl AudioOutput for RecordingOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        let file = dummy_file();
        let (entered_tx, entered_rx) = mpsc::channel();
        let drop_returned = Arc::new(AtomicBool::new(false));
        let calls_after_drop = Arc::new(AtomicUsize::new(0));
        let peer = SlowSendPeer {
            events: VecDeque::from([
                ring_init(1),
                ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 0 }),
                ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 1_000 }),
            ]),
            entered_tx: Some(entered_tx),
            drop_returned: Arc::clone(&drop_returned),
            calls_after_drop: Arc::clone(&calls_after_drop),
        };
        let out_drop_returned = Arc::clone(&drop_returned);
        let out_calls_after = Arc::clone(&calls_after_drop);
        let mut driver = AudioThread::spawn_inner(
            file,
            0,
            false,
            Arc::new(StopGate::new()),
            Box::new(move || {
                Ok(RecordingOutput {
                    drop_returned: Arc::clone(&out_drop_returned),
                    calls_after_drop: Arc::clone(&out_calls_after),
                })
            }),
            move || Ok((peer, MockRing::new(), 42)),
            100,
        )
        .expect("spawn slow send");
        let finished = driver.finished_flag();

        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)), Ok(()));
        // Empile des commandes qui tenteraient seek/play si la barrière ne les bloquait pas.
        let _ = driver.seek(50_000);
        driver.set_paused(true);
        driver.set_paused(false);

        let drop_start = std::time::Instant::now();
        drop(driver);
        let drop_elapsed = drop_start.elapsed();
        drop_returned.store(true, Ordering::Release);

        assert!(
            drop_elapsed < Duration::from_millis(600),
            "Drop doit rendre la main en < 300 ms + marge, mesuré {drop_elapsed:?}"
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::Acquire), "le fil pilote doit se terminer");
        assert_eq!(
            calls_after_drop.load(Ordering::Relaxed),
            0,
            "aucun send, seek, open ou play ne doit être enregistré après Drop"
        );
    }

    /// GIVEN un appel en cours sous barrière pour chacun de `open`, `seek`, `send` et `play`
    /// WHEN `AudioThread` est détruit pendant cet appel
    /// THEN le compteur d'appels ne bouge plus après le retour de `Drop`.
    #[test]
    fn given_drop_during_open_seek_send_or_play_then_call_counter_frozen_after_drop() {
        use std::sync::atomic::AtomicUsize;

        #[derive(Clone, Copy)]
        enum TargetOp {
            Open,
            Seek,
            Send,
            Play,
        }

        struct CountedPeer {
            events: VecDeque<ChildEvent>,
            target: TargetOp,
            entered_tx: Option<mpsc::Sender<()>>,
            counter: Arc<AtomicUsize>,
        }
        impl AudioPeer for CountedPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.events.pop_front()
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                self.counter.fetch_add(1, Ordering::SeqCst);
                if matches!(self.target, TargetOp::Open)
                    && let Some(tx) = self.entered_tx.take()
                {
                    let _ = tx.send(());
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                self.counter.fetch_add(1, Ordering::SeqCst);
                if matches!(self.target, TargetOp::Seek)
                    && let Some(tx) = self.entered_tx.take()
                {
                    let _ = tx.send(());
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                self.counter.fetch_add(1, Ordering::SeqCst);
                if matches!(self.target, TargetOp::Send)
                    && let Some(tx) = self.entered_tx.take()
                {
                    let _ = tx.send(());
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(())
            }
            fn stop(&mut self) {}
        }

        struct CountedOutput {
            target: TargetOp,
            entered_tx: Option<mpsc::Sender<()>>,
            counter: Arc<AtomicUsize>,
        }
        impl AudioOutput for CountedOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                self.counter.fetch_add(1, Ordering::SeqCst);
                if matches!(self.target, TargetOp::Play)
                    && let Some(tx) = self.entered_tx.take()
                {
                    let _ = tx.send(());
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        for target in [TargetOp::Open, TargetOp::Seek, TargetOp::Send, TargetOp::Play] {
            let file = dummy_file();
            let (entered_tx, entered_rx) = mpsc::channel();
            let counter = Arc::new(AtomicUsize::new(0));
            let events = match target {
                TargetOp::Open => VecDeque::from([
                    ChildEvent::Message(Message::Hello { role: Role::Audio }),
                    ChildEvent::Message(Message::Hello { role: Role::Audio }),
                ]),
                TargetOp::Seek => VecDeque::from([ring_init(1)]),
                TargetOp::Send => VecDeque::from([
                    ring_init(1),
                    ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 0 }),
                    ChildEvent::Message(Message::AudioBlockReady {
                        epoch: 1,
                        offset_bytes: 0,
                        frames: 64,
                        pts_us: 1_000,
                    }),
                ]),
                TargetOp::Play => VecDeque::from([ring_init(1)]),
            };
            let (peer_tx, out_tx) = match target {
                TargetOp::Play => (None, Some(entered_tx)),
                _ => (Some(entered_tx), None),
            };
            let peer = CountedPeer { events, target, entered_tx: peer_tx, counter: Arc::clone(&counter) };
            let out_counter = Arc::clone(&counter);
            let mut out_tx_slot = out_tx;
            let mut driver = AudioThread::spawn_inner(
                file,
                0,
                false,
                Arc::new(StopGate::new()),
                Box::new(move || {
                    Ok(CountedOutput { target, entered_tx: out_tx_slot.take(), counter: Arc::clone(&out_counter) })
                }),
                move || Ok((peer, MockRing::new(), 42)),
                100,
            )
            .expect("spawn target op");
            let finished = driver.finished_flag();

            if matches!(target, TargetOp::Seek) {
                driver.seek(10_000).expect("seek 1");
                driver.seek(20_000).expect("seek 2");
            }
            assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)), Ok(()));
            // Ajoute d'autres commandes concurrentes juste avant Drop.
            let _ = driver.seek(99_000);
            driver.set_paused(false);

            drop(driver);
            let count_at_drop = counter.load(Ordering::SeqCst);

            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !finished.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(finished.load(Ordering::Acquire), "le fil pilote doit se terminer");
            assert_eq!(
                counter.load(Ordering::SeqCst),
                count_at_drop,
                "le compteur d'appels ne doit plus bouger après le retour de Drop"
            );
        }
    }

    /// GIVEN un `open_output` factice qui dort 500 ms
    /// WHEN `AudioThread` est détruit pendant cette ouverture
    /// THEN `Drop` rend la main en moins de 50 ms, la sortie est fermée sans `play` ni `push`,
    /// et `finished_flag` passe à vrai.
    #[test]
    fn given_open_output_sleeping_500ms_when_drop_then_returns_under_50ms_and_closes_without_play_or_push() {
        use std::sync::atomic::AtomicUsize;

        struct ObservedOutput {
            play_calls: Arc<AtomicUsize>,
            push_calls: Arc<AtomicUsize>,
            stop_calls: Arc<AtomicUsize>,
        }
        impl AudioOutput for ObservedOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                self.push_calls.fetch_add(1, Ordering::SeqCst);
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                self.play_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {
                self.stop_calls.fetch_add(1, Ordering::SeqCst);
            }
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        let file = dummy_file();
        let (entered_tx, entered_rx) = mpsc::channel();
        let play_calls = Arc::new(AtomicUsize::new(0));
        let push_calls = Arc::new(AtomicUsize::new(0));
        let stop_calls = Arc::new(AtomicUsize::new(0));
        let peer = MockAudioPeer::new([
            ring_init(1),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 0 }),
        ]);

        let mut entered_slot = Some(entered_tx);
        let play_c = Arc::clone(&play_calls);
        let push_c = Arc::clone(&push_calls);
        let stop_c = Arc::clone(&stop_calls);
        let driver = AudioThread::spawn_inner(
            file,
            0,
            false,
            Arc::new(StopGate::new()),
            Box::new(move || {
                if let Some(tx) = entered_slot.take() {
                    let _ = tx.send(());
                }
                thread::sleep(Duration::from_millis(500));
                Ok(ObservedOutput {
                    play_calls: Arc::clone(&play_c),
                    push_calls: Arc::clone(&push_c),
                    stop_calls: Arc::clone(&stop_c),
                })
            }),
            move || Ok((peer, MockRing::new(), 42)),
            100,
        )
        .expect("spawn slow open_output");
        let finished = driver.finished_flag();

        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)), Ok(()));
        let drop_start = std::time::Instant::now();
        drop(driver);
        let drop_elapsed = drop_start.elapsed();
        assert!(
            drop_elapsed < Duration::from_millis(50),
            "Drop doit rendre la main en < 50 ms pendant open_output (500 ms), mesuré {drop_elapsed:?}"
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::Acquire), "finished_flag doit passer à vrai");
        assert_eq!(stop_calls.load(Ordering::SeqCst), 1, "la sortie doit être fermée sur le pilote");
        assert_eq!(play_calls.load(Ordering::SeqCst), 0, "aucun play après Drop");
        assert_eq!(push_calls.load(Ordering::SeqCst), 0, "aucun push après Drop");
    }

    /// GIVEN 200 `AudioThread` détruits à des instants aléatoires pendant un flux actif
    /// WHEN `Drop` rend la main
    /// THEN zéro appel (`open`, `seek`, `send`, `play`) n'est enregistré après `Drop`.
    #[test]
    fn given_200_random_drops_then_zero_calls_after_drop() {
        use std::sync::atomic::AtomicUsize;

        struct FuzzPeer {
            events: VecDeque<ChildEvent>,
            drop_returned: Arc<AtomicBool>,
            calls_after_drop: Arc<AtomicUsize>,
        }
        impl AudioPeer for FuzzPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.events.pop_front()
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn seek(&mut self, _epoch: u32, _mode: SeekMode, _target_us: i64) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn stop(&mut self) {}
        }

        struct FuzzOutput {
            drop_returned: Arc<AtomicBool>,
            calls_after_drop: Arc<AtomicUsize>,
        }
        impl AudioOutput for FuzzOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                if self.drop_returned.load(Ordering::Acquire) {
                    self.calls_after_drop.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        let mut rng: u64 = 0x5EED_C0DE_1500_0200;
        let mut next_u64 = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng
        };

        let mut finished_flags = Vec::with_capacity(200);
        let file = dummy_file();

        for iter in 0..200u32 {
            let drop_returned = Arc::new(AtomicBool::new(false));
            let calls_after_drop = Arc::new(AtomicUsize::new(0));
            let peer = FuzzPeer {
                events: VecDeque::from([
                    ChildEvent::Message(Message::Hello { role: Role::Audio }),
                    ring_init(1),
                    ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 0 }),
                    ChildEvent::Message(Message::AudioBlockReady {
                        epoch: 1,
                        offset_bytes: 0,
                        frames: 64,
                        pts_us: 1_000,
                    }),
                ]),
                drop_returned: Arc::clone(&drop_returned),
                calls_after_drop: Arc::clone(&calls_after_drop),
            };
            let out_drop_returned = Arc::clone(&drop_returned);
            let out_calls_after = Arc::clone(&calls_after_drop);
            let mut driver = AudioThread::spawn_inner(
                file.try_clone().expect("clone"),
                0,
                iter % 2 == 0,
                Arc::new(StopGate::new()),
                Box::new(move || {
                    Ok(FuzzOutput {
                        drop_returned: Arc::clone(&out_drop_returned),
                        calls_after_drop: Arc::clone(&out_calls_after),
                    })
                }),
                move || Ok((peer, MockRing::new(), 42)),
                100,
            )
            .expect("spawn fuzz");
            let finished = driver.finished_flag();

            let delay_us = next_u64() % 1_500;
            if delay_us > 0 {
                thread::sleep(Duration::from_micros(delay_us));
            }
            driver.set_paused(false);
            let _ = driver.seek((iter as i64) * 1_000);
            if next_u64() % 3 == 0 {
                thread::sleep(Duration::from_micros(next_u64() % 500));
            }
            let drop_start = std::time::Instant::now();
            drop(driver);
            let drop_elapsed = drop_start.elapsed();
            drop_returned.store(true, Ordering::Release);
            assert!(
                drop_elapsed < Duration::from_millis(20),
                "Drop sans verrou doit rendre la main en < 20 ms, mesuré {drop_elapsed:?}"
            );
            finished_flags.push((finished, calls_after_drop));
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while finished_flags.iter().any(|(f, _)| !f.load(Ordering::Acquire)) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            finished_flags.iter().all(|(f, _)| f.load(Ordering::Acquire)),
            "tous les fils pilotes doivent se terminer"
        );
        for (idx, (_, calls)) in finished_flags.iter().enumerate() {
            let count = calls.load(Ordering::Relaxed);
            assert!(
                count <= 1,
                "au plus l'appel déjà en vol avant Drop peut se terminer (itération {idx}, observé {count})"
            );
        }
    }

    /// GIVEN un pilote audio occupé et une file de commandes fortement remplie
    /// WHEN `Drop` est appelé
    /// THEN `Drop` rend la main en moins de 20 ms sans bloquer sur le canal de commandes.
    #[test]
    fn given_busy_driver_and_full_command_queue_when_drop_then_returns_under_20ms() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let file = dummy_file();
        let mut driver = AudioThread::spawn_with_starter(file, 0, false, open_mock_output, move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            Ok((MockAudioPeer::new([]), MockRing::new(), 42))
        })
        .expect("spawn busy driver");
        let finished = driver.finished_flag();

        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(2)), Ok(()));
        for i in 0..4096i64 {
            driver.set_paused(i % 2 == 0);
            let _ = driver.seek(i * 1_000);
        }

        let drop_start = std::time::Instant::now();
        drop(driver);
        let drop_elapsed = drop_start.elapsed();
        assert!(
            drop_elapsed < Duration::from_millis(20),
            "Drop avec pilote occupé et file de commandes pleine doit prendre < 20 ms, mesuré {drop_elapsed:?}"
        );

        let _ = release_tx.send(());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !finished.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(finished.load(Ordering::Acquire), "finished_flag doit passer à vrai après libération du pilote");
    }

    /// GIVEN un pipeline avec du PCM en attente et une perte de périphérique
    /// WHEN `check_and_recover` observe l'arrêt (`stop_gate.stop()`) et renvoie `Ok(false)` pendant `poll`
    /// THEN `poll` retourne aussitôt sans aucun nouvel appel à `push_interleaved`.
    #[test]
    fn given_stop_during_recover_ok_false_with_pending_pcm_when_poll_then_no_push() {
        use std::sync::atomic::AtomicUsize;

        struct RecoverStopOutput {
            stop_gate: Arc<StopGate>,
            device_lost: Arc<AtomicBool>,
            push_calls: Arc<AtomicUsize>,
            recover_calls: Arc<AtomicUsize>,
            stop_calls: Arc<AtomicUsize>,
        }

        impl AudioOutput for RecoverStopOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, _samples: &[f32]) -> Result<usize, PcmError> {
                self.push_calls.fetch_add(1, Ordering::SeqCst);
                // Tampon plein au 1er tour pour laisser du PCM en attente dans `pending_pcm`.
                Ok(0)
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {
                self.stop_calls.fetch_add(1, Ordering::SeqCst);
            }
            fn is_device_lost(&self) -> bool {
                self.device_lost.load(Ordering::Acquire)
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                self.recover_calls.fetch_add(1, Ordering::SeqCst);
                self.stop_gate.stop();
                Ok(false)
            }
        }

        let stop_gate = Arc::new(StopGate::new());
        let device_lost = Arc::new(AtomicBool::new(false));
        let push_calls = Arc::new(AtomicUsize::new(0));
        let recover_calls = Arc::new(AtomicUsize::new(0));
        let stop_calls = Arc::new(AtomicUsize::new(0));

        let out_stop = Arc::clone(&stop_gate);
        let out_lost = Arc::clone(&device_lost);
        let out_push = Arc::clone(&push_calls);
        let out_recover = Arc::clone(&recover_calls);
        let out_stop_calls = Arc::clone(&stop_calls);

        let peer = MockAudioPeer::new([
            ring_init(1),
            ChildEvent::Message(Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 64, pts_us: 0 }),
        ]);
        let mut pipeline = AudioPipeline::from_parts_with_stop(
            peer,
            MockRing::new(),
            42,
            Box::new(move || {
                Ok(RecoverStopOutput {
                    stop_gate: Arc::clone(&out_stop),
                    device_lost: Arc::clone(&out_lost),
                    push_calls: Arc::clone(&out_push),
                    recover_calls: Arc::clone(&out_recover),
                    stop_calls: Arc::clone(&out_stop_calls),
                })
            }),
            0,
            false,
            Arc::clone(&stop_gate),
            100,
        );

        let file = dummy_file();
        // 1er poll : réception d'un bloc PCM et saturation de la sortie -> PCM laissé en attente.
        pipeline.poll(&file).expect("premier poll");
        assert_eq!(pipeline.blocks_received(), 1);
        let pushes_before = push_calls.load(Ordering::SeqCst);
        assert!(pushes_before >= 1, "le premier poll doit tenter un push et laisser du PCM en attente");

        // 2e poll : perte de périphérique, récupération qui voit l'arrêt et renvoie Ok(false).
        device_lost.store(true, Ordering::Release);
        pipeline.poll(&file).expect("poll pendant arrêt en récupération");

        assert_eq!(recover_calls.load(Ordering::SeqCst), 1, "check_and_recover doit avoir été appelé une fois");
        assert_eq!(
            push_calls.load(Ordering::SeqCst),
            pushes_before,
            "aucun push_interleaved ne doit être appelé après arrêt pendant check_and_recover"
        );
        assert_eq!(stop_calls.load(Ordering::SeqCst), 1, "la sortie doit être arrêtée avant de sortir de poll");
    }

    /// GIVEN un `AudioPipeline` actif WHEN 100 seek rapproches sont demandes
    /// THEN au plus 1 `Seek` est en vol, le gate est leve au premier `AudioBlockReady` ou `Eos`
    /// de l'epoque courante, et la derniere cible l'emporte.
    #[test]
    fn given_seek_in_flight_when_100_rapid_seeks_then_at_most_one_in_flight_and_last_target_wins() {
        let peer = MockAudioPeer::new([ring_init(1)]);
        let seeks = Arc::clone(&peer.seeks);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
        let file = dummy_file();
        pipeline.poll(&file).expect("init anneau");

        // 100 seeks consecutifs sans reponse intermediaire du fils.
        for i in 1..=100i64 {
            pipeline.seek(i * 10_000).expect("seek accepte");
        }
        assert_eq!(
            *seeks.lock().expect("seeks"),
            vec![(2, SeekMode::Precise, 10_000)],
            "au plus 1 Seek en vol pendant la rafale"
        );

        // Premier AudioBlockReady de l'epoque 2 : leve le gate et relance uniquement la derniere cible (1_000_000).
        pipeline.child.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
            epoch: 2,
            offset_bytes: 0,
            frames: 64,
            pts_us: 10_000,
        }));
        pipeline.poll(&file).expect("poll apres 1er seek");
        assert_eq!(
            *seeks.lock().expect("seeks"),
            vec![(2, SeekMode::Precise, 10_000), (3, SeekMode::Precise, 1_000_000)],
            "seule la derniere cible en attente doit partir"
        );
        assert_eq!(pipeline.blocks_received(), 0, "le bloc intermediaire obsolete ne doit pas etre joue");

        // Reponse sur l'epoque 3 : le bloc final est delivre et aucun nouveau Seek ne part.
        pipeline.child.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
            epoch: 3,
            offset_bytes: 0,
            frames: 64,
            pts_us: 1_000_000,
        }));
        pipeline.poll(&file).expect("poll bloc final");
        assert_eq!(pipeline.blocks_received(), 1, "le bloc final doit etre delivre");

        // Meme mecanisme quand le Seek en vol aboutit sur Eos de l'epoque courante.
        pipeline.seek(90_000_000).expect("seek vers fin");
        pipeline.seek(250_000).expect("seek arriere en attente");
        assert_eq!(seeks.lock().expect("seeks").len(), 3, "toujours au plus 1 Seek en vol");
        pipeline.child.events.push_back(ChildEvent::Message(Message::Eos { epoch: 4 }));
        pipeline.poll(&file).expect("poll Eos qui relance la cible en attente");
        assert!(!pipeline.is_eos(), "Eos intermediaire suivi d'un seek en attente ne fige pas eos");
        assert_eq!(
            *seeks.lock().expect("seeks"),
            vec![
                (2, SeekMode::Precise, 10_000),
                (3, SeekMode::Precise, 1_000_000),
                (4, SeekMode::Precise, 90_000_000),
                (5, SeekMode::Precise, 250_000),
            ]
        );
    }

    /// GIVEN un `AudioThread` actif WHEN 100 `AudioCmd::Seek` sont empiles en rafale
    /// THEN les commandes sont fusionnees, au plus 1 `Seek` est en vol, 0 erreur et le dernier bloc porte la derniere cible.
    #[test]
    fn given_audio_thread_when_100_queued_seeks_then_coalesced_to_last_target() {
        use std::sync::atomic::AtomicUsize;

        struct BurstPeer {
            events: VecDeque<ChildEvent>,
            in_flight_epochs: Vec<u32>,
            in_flight_now: Arc<AtomicUsize>,
            max_in_flight: Arc<AtomicUsize>,
            seeks: Arc<Mutex<Vec<(u32, i64)>>>,
            last_delivered_pts: Arc<Mutex<Option<i64>>>,
        }

        impl AudioPeer for BurstPeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                let event = self.events.pop_front()?;
                match &event {
                    ChildEvent::Message(Message::AudioBlockReady { epoch, pts_us, .. }) => {
                        if let Some(pos) = self.in_flight_epochs.iter().position(|e| e == epoch) {
                            self.in_flight_epochs.remove(pos);
                            self.in_flight_now.store(self.in_flight_epochs.len(), Ordering::SeqCst);
                        }
                        *self.last_delivered_pts.lock().expect("pts") = Some(*pts_us);
                    }
                    ChildEvent::Message(Message::Eos { epoch }) => {
                        if let Some(pos) = self.in_flight_epochs.iter().position(|e| e == epoch) {
                            self.in_flight_epochs.remove(pos);
                            self.in_flight_now.store(self.in_flight_epochs.len(), Ordering::SeqCst);
                        }
                    }
                    _ => {}
                }
                Some(event)
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, epoch: u32, _mode: SeekMode, target_us: i64) -> Result<(), SendError> {
                self.in_flight_epochs.push(epoch);
                let active = self.in_flight_epochs.len();
                self.in_flight_now.store(active, Ordering::SeqCst);
                self.max_in_flight.fetch_max(active, Ordering::SeqCst);
                self.seeks.lock().expect("seeks").push((epoch, target_us));
                // Le seek reste en vol jusqu'a livraison de son AudioBlockReady dans next_event().
                self.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
                    epoch,
                    offset_bytes: 0,
                    frames: 64,
                    pts_us: target_us,
                }));
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {}
        }

        let in_flight_now = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let seeks = Arc::new(Mutex::new(Vec::new()));
        let last_pts = Arc::new(Mutex::new(None));
        let peer = BurstPeer {
            events: VecDeque::from([ring_init(1)]),
            in_flight_epochs: Vec::new(),
            in_flight_now: Arc::clone(&in_flight_now),
            max_in_flight: Arc::clone(&max_in_flight),
            seeks: Arc::clone(&seeks),
            last_delivered_pts: Arc::clone(&last_pts),
        };
        let file = dummy_file();
        let mut driver =
            AudioThread::spawn_from_parts(peer, MockRing::new(), 42, open_mock_output, dummy_file(), 0, false)
                .expect("spawn AudioThread");

        let start = std::time::Instant::now();
        for i in 1..=100i64 {
            driver.seek(i * 10_000).expect("seek non bloquant");
        }
        assert!(start.elapsed() < Duration::from_millis(50), "100 seek sur le fil moteur doivent rester rapides");

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            driver.poll(&file).expect("aucune erreur attendue");
            if *last_pts.lock().expect("pts") == Some(1_000_000)
                && driver.blocks_received().load(Ordering::Acquire) >= 1
                && in_flight_now.load(Ordering::SeqCst) == 0
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "exactement 1 Seek IPC en vol au maximum pendant la rafale"
        );
        assert_eq!(in_flight_now.load(Ordering::SeqCst), 0, "aucun Seek IPC ne doit rester en vol apres acquittement");
        assert_eq!(*last_pts.lock().expect("pts"), Some(1_000_000), "la derniere cible doit l'emporter");
        assert!(
            seeks.lock().expect("seeks").len() < 100,
            "les 100 seek empiles doivent etre fusionnes, envoyes : {}",
            seeks.lock().expect("seeks").len()
        );
    }

    /// GIVEN un `AudioThread` en pause dont la sortie WASAPI contient deja du PCM
    /// WHEN `Seek` puis `SetPaused(false)` arrivent dans le meme lot de commandes
    /// THEN le vidage du tampon (`clear`) et le `Seek` IPC s'executent avant la reprise (`play`).
    #[test]
    fn given_paused_audio_thread_when_seek_then_resume_in_same_batch_then_clear_before_play() {
        use std::sync::mpsc as std_mpsc;

        #[derive(Debug, Clone, PartialEq, Eq)]
        enum TraceOp {
            Clear,
            Play,
            Pause,
            Seek(i64),
        }

        struct TracingOutput {
            log: Arc<Mutex<Vec<TraceOp>>>,
        }

        impl AudioOutput for TracingOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                Ok(samples.len())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                self.log.lock().expect("log").push(TraceOp::Play);
                Ok(())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                self.log.lock().expect("log").push(TraceOp::Pause);
                Ok(())
            }
            fn clear(&mut self) {
                self.log.lock().expect("log").push(TraceOp::Clear);
            }
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
        }

        struct GatePeer {
            events: VecDeque<ChildEvent>,
            log: Arc<Mutex<Vec<TraceOp>>>,
            ring_sent: bool,
            ready_tx: Option<std_mpsc::Sender<()>>,
            release_rx: Option<std_mpsc::Receiver<()>>,
        }

        impl AudioPeer for GatePeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                if let Some(ev) = self.events.pop_front() {
                    self.ring_sent = true;
                    return Some(ev);
                }
                if self.ring_sent {
                    if let Some(tx) = self.ready_tx.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.release_rx.take() {
                        let _ = rx.recv_timeout(Duration::from_secs(2));
                    }
                }
                None
            }
            fn open(&mut self, _file: &File, _epoch: u32, _start_us: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, epoch: u32, _mode: SeekMode, target_us: i64) -> Result<(), SendError> {
                self.log.lock().expect("log").push(TraceOp::Seek(target_us));
                self.events.push_back(ChildEvent::Message(Message::AudioBlockReady {
                    epoch,
                    offset_bytes: 0,
                    frames: 64,
                    pts_us: target_us,
                }));
                Ok(())
            }
            fn send(&mut self, _message: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {}
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let (ready_tx, ready_rx) = std_mpsc::channel();
        let (release_tx, release_rx) = std_mpsc::channel();
        let peer = GatePeer {
            events: VecDeque::from([ring_init(1)]),
            log: Arc::clone(&log),
            ring_sent: false,
            ready_tx: Some(ready_tx),
            release_rx: Some(release_rx),
        };
        let log_for_output = Arc::clone(&log);
        let open_tracing_output: OpenOutputFn<TracingOutput> =
            Box::new(move || Ok(TracingOutput { log: Arc::clone(&log_for_output) }));
        let stop_gate = Arc::new(StopGate::new());
        let mut driver = AudioThread::spawn_inner(
            dummy_file(),
            0,
            true,
            stop_gate,
            open_tracing_output,
            move || Ok((peer, MockRing::new(), 42)),
            100,
        )
        .expect("spawn AudioThread");

        // Attend que la sortie soit ouverte (en pause) et que le fil audio soit bloque dans poll(),
        // ce qui garantit que les deux commandes suivantes entrent dans le meme appel `drain_audio_cmds`.
        ready_rx.recv_timeout(Duration::from_secs(2)).expect("ring_init traite");
        driver.seek(150_000).expect("seek non bloquant");
        driver.set_paused(false);
        let _ = release_tx.send(());

        let file = dummy_file();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            driver.poll(&file).expect("aucune erreur attendue");
            let ops = log.lock().expect("log");
            if ops.contains(&TraceOp::Play) && ops.contains(&TraceOp::Clear) && ops.contains(&TraceOp::Seek(150_000)) {
                break;
            }
            drop(ops);
            std::thread::sleep(Duration::from_millis(5));
        }

        let ops = log.lock().expect("log").clone();
        let clear_idx = ops.iter().position(|op| *op == TraceOp::Clear).expect("clear attendu");
        let seek_idx = ops.iter().position(|op| *op == TraceOp::Seek(150_000)).expect("seek attendu");
        let play_idx = ops.iter().position(|op| *op == TraceOp::Play).expect("play attendu");
        assert!(
            clear_idx < play_idx && seek_idx < play_idx,
            "clear et seek doivent preceder play dans le meme lot, ordre observe : {ops:?}"
        );
    }

    struct RecordingOutput {
        samples: Arc<Mutex<Vec<f32>>>,
    }

    impl AudioOutput for RecordingOutput {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u8 {
            2
        }

        fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
            self.samples.lock().expect("samples").extend_from_slice(samples);
            Ok(samples.len())
        }

        fn play(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }

        fn pause(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }

        fn clear(&mut self) {}
        fn stop(&mut self) {}

        fn is_device_lost(&self) -> bool {
            false
        }

        fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
            Ok(false)
        }
    }

    fn recording_pipeline(
        events: impl IntoIterator<Item = ChildEvent>,
        captured: &Arc<Mutex<Vec<f32>>>,
    ) -> AudioPipeline<MockAudioPeer, MockRing, RecordingOutput> {
        recording_pipeline_with_volume(events, captured, 100)
    }

    fn recording_pipeline_with_volume(
        events: impl IntoIterator<Item = ChildEvent>,
        captured: &Arc<Mutex<Vec<f32>>>,
        volume: i32,
    ) -> AudioPipeline<MockAudioPeer, MockRing, RecordingOutput> {
        let peer = MockAudioPeer::new(events);
        let samples = Arc::clone(captured);
        AudioPipeline::from_parts_with_stop(
            peer,
            MockRing::new(),
            42,
            Box::new(move || Ok(RecordingOutput { samples: Arc::clone(&samples) })),
            0,
            false,
            Arc::new(StopGate::new()),
            volume,
        )
    }

    fn block_ready(epoch: u32, offset_bytes: u32, frames: u32, pts_us: i64) -> ChildEvent {
        ChildEvent::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })
    }

    #[test]
    fn given_volume_set_when_a_block_is_played_then_samples_are_scaled_and_bounds_hold() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut pipeline = recording_pipeline([ring_init(1), block_ready(1, 0, 64, 0)], &captured);
        pipeline.set_volume(50);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| *s == 0.125), "50 % de 0.25 : {samples:?}");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut silent = recording_pipeline([ring_init(1), block_ready(1, 0, 64, 0)], &captured);
        silent.set_volume(-10);
        silent.poll(&file).expect("poll silencieux");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| *s == 0.0), "borne basse à 0 %");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut full = recording_pipeline([ring_init(1), block_ready(1, 0, 64, 0)], &captured);
        full.set_volume(150);
        full.poll(&file).expect("poll plein");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| *s == 0.25), "borne haute à 100 %");
    }

    #[test]
    fn given_restored_volume_when_first_block_played_then_samples_start_at_that_volume() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut pipeline = recording_pipeline_with_volume([ring_init(1), block_ready(1, 0, 64, 0)], &captured, 40);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| (*s - 0.1).abs() < 1e-6), "40 % de 0.25 dès le premier bloc : {samples:?}");
    }

    #[test]
    fn given_volume_set_when_seek_and_pause_happen_then_volume_is_kept() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut pipeline = recording_pipeline([ring_init(1), block_ready(1, 0, 64, 0)], &captured);
        pipeline.set_volume(50);
        let file = dummy_file();
        pipeline.poll(&file).expect("premier poll");
        captured.lock().expect("samples").clear();

        pipeline.seek(500_000).expect("seek");
        pipeline.set_paused(true);
        pipeline.poll(&file).expect("poll en pause");
        assert!(captured.lock().expect("samples").is_empty(), "rien n'est poussé en pause");

        pipeline.set_paused(false);
        pipeline.child.events.push_back(block_ready(2, 0, 64, 500_000));
        pipeline.poll(&file).expect("poll après reprise");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| *s == 0.125), "volume 50 % conservé après saut et pause : {samples:?}");
    }

    #[derive(Default)]
    struct ClockOutputState {
        frames_played: std::sync::atomic::AtomicU64,
        latency_us: std::sync::atomic::AtomicU64,
        queued_samples: std::sync::atomic::AtomicU64,
        pushed_samples: AtomicU64,
        clear_calls: AtomicU64,
        recover_attempts: AtomicU64,
        play_fails: AtomicBool,
        device_lost: AtomicBool,
        recover_fails: AtomicBool,
    }

    thread_local! {
        static CLOCK_OUTPUT_STATE: std::cell::RefCell<Option<Arc<ClockOutputState>>> =
            const { std::cell::RefCell::new(None) };
    }

    struct ClockOutput {
        state: Arc<ClockOutputState>,
    }

    fn install_clock_output() -> Arc<ClockOutputState> {
        let state = Arc::new(ClockOutputState::default());
        CLOCK_OUTPUT_STATE.with(|slot| *slot.borrow_mut() = Some(Arc::clone(&state)));
        state
    }

    fn open_clock_output() -> Result<ClockOutput, AudioOutputError> {
        let state = CLOCK_OUTPUT_STATE.with(|slot| slot.borrow().clone()).ok_or(AudioOutputError::DeviceUnavailable)?;
        Ok(ClockOutput { state })
    }

    fn open_unavailable_output() -> Result<ClockOutput, AudioOutputError> {
        Err(AudioOutputError::DeviceUnavailable)
    }

    impl AudioOutput for ClockOutput {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u8 {
            2
        }

        fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
            self.state.pushed_samples.fetch_add(samples.len() as u64, Ordering::AcqRel);
            Ok(samples.len())
        }

        fn play(&mut self) -> Result<(), AudioOutputError> {
            if self.state.play_fails.load(Ordering::Acquire) {
                Err(AudioOutputError::StreamPlay("ZZ-TEST-échec-play".into()))
            } else {
                Ok(())
            }
        }

        fn pause(&mut self) -> Result<(), AudioOutputError> {
            Ok(())
        }

        fn clear(&mut self) {
            self.state.clear_calls.fetch_add(1, Ordering::AcqRel);
        }

        fn stop(&mut self) {}

        fn is_device_lost(&self) -> bool {
            self.state.device_lost.load(Ordering::Acquire)
        }

        fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
            self.state.recover_attempts.fetch_add(1, Ordering::AcqRel);
            if self.state.recover_fails.load(Ordering::Acquire) {
                Err(AudioOutputError::StreamOpen("ZZ-TEST-coupure".into()))
            } else {
                self.state.device_lost.store(false, Ordering::Release);
                Ok(true)
            }
        }

        fn frames_played(&self) -> u64 {
            self.state.frames_played.load(Ordering::Acquire)
        }

        fn latency_us(&self) -> u64 {
            self.state.latency_us.load(Ordering::Acquire)
        }

        fn clock_snapshot(&self) -> (u64, u64) {
            (self.state.frames_played.load(Ordering::Acquire), self.state.latency_us.load(Ordering::Acquire))
        }

        fn queued_samples(&self) -> usize {
            self.state.queued_samples.load(Ordering::Acquire) as usize
        }
    }

    fn clock_pipeline(
        events: impl IntoIterator<Item = ChildEvent>,
        open: fn() -> Result<ClockOutput, AudioOutputError>,
    ) -> AudioPipeline<MockAudioPeer, MockRing, ClockOutput> {
        AudioPipeline::from_parts(MockAudioPeer::new(events), MockRing::new(), 42, open, 0, false)
    }

    #[test]
    fn given_a_block_is_played_when_output_consumes_frames_then_audio_clock_corrects_latency() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        state.latency_us.store(10_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 1_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.clock_position_us(), Some(990_000), "premier bloc au PTS 1 s, latence de 10 ms retirée");

        // 2400 trames de sortie consommées = 50 ms à 48 kHz.
        state.frames_played.store(1_000 + 2_400, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(1_040_000));
    }

    #[test]
    fn given_latency_increase_without_new_frames_when_clock_queried_then_position_never_goes_backwards() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 1_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.clock_position_us(), Some(1_000_000));
        state.frames_played.store(1_000 + 2_400, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(1_050_000));

        // Une latence qui augmente sans nouvelle trame ferait reculer la position calculée : elle est refusée.
        state.latency_us.store(20_000, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(1_050_000), "l'horloge ne recule jamais");

        state.frames_played.store(1_000 + 2_400 + 1_920, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(1_070_000));
    }

    #[test]
    fn given_driver_reports_absurd_latency_when_clock_queried_then_it_is_ignored() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        state.latency_us.store(10_000_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 1_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert_eq!(
            pipeline.clock_position_us(),
            Some(1_000_000),
            "une latence pilote absurde ne doit pas décaler l'horloge"
        );
    }

    #[test]
    fn given_output_play_fails_when_ring_initialises_then_poll_reports_audio_stopped_and_clock_is_unavailable() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        state.play_fails.store(true, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 1_000_000)], open_clock_output);
        let file = dummy_file();
        assert_eq!(pipeline.poll(&file), Err(ErrorKind::AudioStopped));
        assert_eq!(pipeline.clock_position_us(), None);
    }

    #[test]
    fn given_resume_play_fails_when_paused_then_poll_reports_audio_stopped_and_clock_is_unavailable() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        state.play_fails.store(true, Ordering::Release);
        let mut pipeline = AudioPipeline::from_parts(
            MockAudioPeer::new([ring_init(1), block_ready(1, 0, 480, 1_000_000)]),
            MockRing::new(),
            42,
            open_clock_output,
            0,
            true,
        );
        let file = dummy_file();
        pipeline.poll(&file).expect("initialisation en pause");
        pipeline.set_paused(false);
        assert_eq!(pipeline.clock_position_us(), None);
        assert_eq!(pipeline.poll(&file), Err(ErrorKind::AudioStopped));
    }

    #[test]
    fn given_audio_clock_seek_when_new_epoch_block_arrives_then_clock_reanchors_on_target() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let events = [ring_init(1), block_ready(1, 0, 480, 1_000_000)];
        let mut pipeline = clock_pipeline(events, open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert_eq!(pipeline.clock_position_us(), Some(1_000_000));
        pipeline.seek(2_000_000).expect("seek");
        assert_eq!(pipeline.clock_position_us(), None, "l'ancienne position ne survit pas au seek");
        state.frames_played.store(1_000 + 2_400, Ordering::Release);
        pipeline.child.events.push_back(block_ready(2, 0, 480, 2_000_000));
        pipeline.poll(&file).expect("poll nouvelle époque");
        assert_eq!(pipeline.clock_position_us(), Some(2_000_000), "le nouveau bloc ancre la cible du seek");
        state.frames_played.store(1_000 + 2_400 + 960, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(2_020_000));
    }

    #[test]
    fn critere_4_pause_reprise_ne_decale_pas_horloge_audio() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 5_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll initial");
        assert_eq!(pipeline.clock_position_us(), Some(5_000_000));
        pipeline.set_paused(true);
        pipeline.poll(&file).expect("poll en pause");
        assert_eq!(pipeline.clock_position_us(), Some(5_000_000), "pause : horloge figée sans décalage");
        pipeline.set_paused(false);
        state.frames_played.store(1_000 + 960, Ordering::Release);
        assert_eq!(pipeline.clock_position_us(), Some(5_020_000), "reprise : horloge reprend sans saut");
    }

    #[test]
    fn given_no_output_device_when_ring_initialises_then_clock_is_unavailable_without_blocking() {
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 0)], open_unavailable_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("périphérique absent ne produit pas d'erreur bloquante");
        assert_eq!(pipeline.output_state(), AudioOutputState::Unavailable);
        assert_eq!(pipeline.clock_position_us(), None);
        assert_eq!(pipeline.blocks_received(), 1);
    }

    #[test]
    fn given_device_lost_when_polled_then_clock_disappears_and_poll_reports_audio_stopped() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 0)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll initial");
        state.device_lost.store(true, Ordering::Release);
        state.recover_fails.store(true, Ordering::Release);
        assert_eq!(pipeline.poll(&file), Ok(()), "un échec de réouverture reste transitoire");
        assert_eq!(pipeline.clock_position_us(), None);
        std::thread::sleep(Duration::from_millis(550));
        assert_eq!(pipeline.poll(&file), Err(ErrorKind::AudioStopped), "après le délai borné, panne signalée");
    }

    #[test]
    fn given_recovery_fails_once_when_polled_then_next_attempt_succeeds_and_reanchors() {
        let state = install_clock_output();
        state.frames_played.store(1_000, Ordering::Release);
        let mut pipeline = clock_pipeline([ring_init(1), block_ready(1, 0, 480, 1_000_000)], open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll initial");
        assert_eq!(pipeline.clock_position_us(), Some(1_000_000));

        state.device_lost.store(true, Ordering::Release);
        state.recover_fails.store(true, Ordering::Release);
        assert_eq!(pipeline.poll(&file), Ok(()));
        assert_eq!(pipeline.clock_position_us(), None);
        assert_eq!(state.recover_attempts.load(Ordering::Acquire), 1);

        state.recover_fails.store(false, Ordering::Release);
        std::thread::sleep(Duration::from_millis(110));
        pipeline.child.events.push_back(block_ready(1, 0, 480, 1_500_000));
        pipeline.poll(&file).expect("deuxième tentative");
        assert_eq!(state.recover_attempts.load(Ordering::Acquire), 2, "une nouvelle tentative doit avoir lieu");
        assert!(state.clear_calls.load(Ordering::Acquire) >= 1, "la file PCM est vidée à la récupération");
        assert_eq!(pipeline.clock_position_us(), Some(1_500_000), "le nouveau bloc réancre l'horloge");
    }

    #[test]
    fn given_recovery_success_with_pending_pcm_when_polled_then_old_pcm_is_dropped_and_block_released() {
        let state = install_clock_output();
        let peer = MockAudioPeer::new([ring_init(1)]);
        let sent = Arc::clone(&peer.sent);
        let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_clock_output, 0, false);
        let file = dummy_file();
        pipeline.poll(&file).expect("init sortie");
        pipeline.pending_pcm = vec![0.25; 8];
        pipeline.pending_pos = 0;
        pipeline.pending_clock_pts = Some(500_000);
        pipeline.pending_release = Some((64, 32));

        state.device_lost.store(true, Ordering::Release);
        pipeline.poll(&file).expect("récupération");
        assert!(pipeline.pending_pcm.is_empty() && pipeline.pending_release.is_none());
        assert_eq!(state.pushed_samples.load(Ordering::Acquire), 0, "le PCM de l'ancienne sortie n'est pas poussé");
        assert!(
            sent.lock().expect("sent").contains(&Message::AudioBlockRelease { epoch: 1, offset_bytes: 64, frames: 32 }),
            "le bloc retenu est rendu au fils audio"
        );
    }

    #[test]
    fn given_eos_when_output_queue_drained_then_audio_clock_is_finished() {
        let state = install_clock_output();
        state.queued_samples.store(100, Ordering::Release);
        state.latency_us.store(10_000, Ordering::Release);
        let events = [ring_init(1), block_ready(1, 0, 480, 0), ChildEvent::Message(Message::Eos { epoch: 1 })];
        let mut pipeline = clock_pipeline(events, open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert!(!pipeline.clock_finished(), "tant que la sortie n'a pas consommé la file");
        state.queued_samples.store(0, Ordering::Release);
        assert!(!pipeline.clock_finished(), "le dernier tampon du pilote dure encore la latence de sortie");
        std::thread::sleep(Duration::from_millis(15));
        assert!(pipeline.clock_finished());
    }

    #[test]
    fn given_eos_and_absurd_driver_latency_when_clock_finished_then_deadline_is_bounded() {
        let state = install_clock_output();
        state.latency_us.store(10_000_000, Ordering::Release);
        let events = [ring_init(1), block_ready(1, 0, 480, 0), ChildEvent::Message(Message::Eos { epoch: 1 })];
        let mut pipeline = clock_pipeline(events, open_clock_output);
        let file = dummy_file();
        pipeline.poll(&file).expect("poll");
        assert_eq!(state.queued_samples.load(Ordering::Acquire), 0);
        assert!(
            pipeline.clock_finished(),
            "une latence pilote absurde est rejetée et ne repousse pas indéfiniment la fin"
        );
    }

    #[test]
    fn given_clock_anchor_when_position_requested_then_delay_and_latency_are_subtracted() {
        let anchor = AudioClockAnchor {
            base_frames: 100,
            base_pts_us: 1_000_000,
            sample_rate: 48_000,
            delay_frames: 96,
            rate_percent: 100,
        };
        // 4800 trames jouées (100 ms), 96 de délai de rééchantillonnage et 480 de latence (10 ms).
        assert_eq!(anchor.position_us(100 + 4_800 + 96 + 480, 10_000), 1_100_000);
    }

    static THREAD_CLOCK_STATE: Mutex<Option<Arc<ClockOutputState>>> = Mutex::new(None);

    fn open_thread_clock_output() -> Result<ClockOutput, AudioOutputError> {
        let state = THREAD_CLOCK_STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or(AudioOutputError::DeviceUnavailable)?;
        Ok(ClockOutput { state })
    }

    #[test]
    fn given_audio_thread_playing_when_seek_requested_then_clock_is_invalidated_immediately() {
        let state = Arc::new(ClockOutputState::default());
        state.frames_played.store(1_000, Ordering::Release);
        *THREAD_CLOCK_STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&state));
        let peer = MockAudioPeer::new([ring_init(1), block_ready(1, 0, 480, 1_000_000)]);
        let mut thread =
            AudioThread::spawn_from_parts(peer, MockRing::new(), 42, open_thread_clock_output, dummy_file(), 0, false)
                .expect("fil audio de test");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while AudioControl::clock_position_us(&thread) != Some(1_000_000) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(AudioControl::clock_position_us(&thread), Some(1_000_000));
        thread.seek(2_000_000).expect("seek");
        assert_eq!(AudioControl::clock_position_us(&thread), None, "l'ancienne position est invalidée dès la demande");
        drop(thread);
        *THREAD_CLOCK_STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[test]
    fn given_a_volume_command_on_the_audio_thread_queue_when_drained_then_it_reaches_the_pipeline() {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut pipeline = recording_pipeline([ring_init(1), block_ready(1, 0, 64, 0)], &captured);
        let (tx, rx) = mpsc::channel();
        tx.send(AudioCmd::SetVolume(50)).expect("envoi");
        assert!(drain_audio_cmds(&mut pipeline, &rx, &StopGate::new(), None).expect("drain"));
        pipeline.poll(&dummy_file()).expect("poll");
        let samples = captured.lock().expect("samples").clone();
        assert_eq!(samples.len(), 64 * 2);
        assert!(samples.iter().all(|s| *s == 0.125), "commande SetVolume appliquée : {samples:?}");
    }

    /// B6 (non-regression) : GIVEN un flux mono ou stereo WHEN il passe par adapt_channels THEN sortie inchangee au bit pres.
    #[test]
    fn b6_mono_and_stereo_are_bit_exact() {
        let mut dst = Vec::new();
        let stereo = [1.0f32, -1.0, 0.999_999, -0.999_999, 0.0, -0.0, 1e-30, -1e-30, 0.123_456, -0.654_321];
        adapt_channels(&stereo, 2, 2, &mut dst).expect("B6 : stereo");
        assert_eq!(dst.len(), stereo.len());
        for (a, b) in dst.iter().zip(stereo.iter()) {
            assert_eq!(a.to_bits(), b.to_bits(), "B6 : stereo doit etre inchange au bit pres");
        }

        let mono = [1.0f32, -1.0, 0.95, -0.0, 1e-30, 0.42];
        adapt_channels(&mono, 1, 1, &mut dst).expect("B6 : mono->mono");
        for (a, b) in dst.iter().zip(mono.iter()) {
            assert_eq!(a.to_bits(), b.to_bits(), "B6 : mono->mono doit etre inchange au bit pres");
        }

        adapt_channels(&mono, 1, 2, &mut dst).expect("B6 : mono->stereo");
        assert_eq!(dst.len(), mono.len() * 2);
        for (i, &s) in mono.iter().enumerate() {
            assert_eq!(dst[i * 2].to_bits(), s.to_bits(), "B6 : mono->stereo L bit-exact");
            assert_eq!(dst[i * 2 + 1].to_bits(), s.to_bits(), "B6 : mono->stereo R bit-exact");
        }
    }

    /// B5 (principal) : GIVEN AudioRingInit avec 3, 4, 5 ou 7 canaux WHEN le principal le recoit
    /// THEN refus type UnsupportedAudio, arret du fils audio, aucune copie trompeuse L/R seuls.
    #[test]
    fn b5_unsupported_channel_counts_are_rejected_by_pipeline() {
        let mut dst = Vec::new();
        for ch in [3u8, 4, 5, 7] {
            assert_eq!(
                adapt_channels(&vec![0.5; usize::from(ch) * 4], ch, 2, &mut dst),
                Err(PcmError::InvalidChannels(ch))
            );
            assert!(dst.is_empty(), "B5 : adapt_channels ne doit pas copier L/R seuls pour {ch} canaux");

            let init = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
                epoch: 1,
                handle: 42,
                capacity_bytes: AUDIO_RING_CAPACITY_BYTES,
                sample_rate: 48_000,
                channels: ch,
                decoder: "mock".to_string(),
            }));
            let peer = MockAudioPeer::new([init]);
            let stopped = Arc::clone(&peer.stopped);
            let mut pipeline = AudioPipeline::from_parts(peer, MockRing::new(), 42, open_mock_output, 0, false);
            let err = pipeline.poll(&dummy_file()).expect_err("B5 : canaux non pris en charge doivent echouer");
            assert_eq!(err, ErrorKind::UnsupportedAudio);
            assert!(stopped.load(Ordering::Acquire), "B5 : le fils audio doit etre arrete");
        }
    }

    /// B5 (erreur) : une erreur du mixage BS.775 remonte typee au lieu d'etre ignoree.
    #[test]
    fn b5_adapt_channels_propage_les_erreurs_de_mixage() {
        let mut dst = Vec::new();
        for ch in [6u8, 8] {
            let bad = vec![f32::NAN; usize::from(ch)];
            assert_eq!(
                adapt_channels(&bad, ch, 2, &mut dst),
                Err(PcmError::NonFiniteSample),
                "B5 : mixage 6/8 -> 2 avec NaN doit remonter PcmError::NonFiniteSample"
            );
            assert!(dst.is_empty());
            assert_eq!(
                adapt_channels(&bad, ch, 1, &mut dst),
                Err(PcmError::NonFiniteSample),
                "B5 : mixage 6/8 -> 1 avec NaN doit remonter PcmError::NonFiniteSample"
            );
            assert!(dst.is_empty());
        }
        assert_eq!(
            adapt_channels(&[0.5; 3], 3, 2, &mut dst),
            Err(PcmError::InvalidChannels(3)),
            "B5 : canaux non pris en charge doivent remonter PcmError::InvalidChannels"
        );
        assert_eq!(
            adapt_channels(&[0.0; 13], 6, 2, &mut dst),
            Err(PcmError::UnalignedBlock),
            "B5 : bloc non aligne doit remonter PcmError::UnalignedBlock"
        );
    }

    /// B7 (securite) : GIVEN un bloc PCM avec NaN, Inf ou nombre de canaux hors 1..=8
    /// WHEN le principal le recoit THEN rejet, arret du fils audio, principal vivant.
    #[test]
    fn b7_nan_inf_or_invalid_channels_reject_and_stop_child() {
        struct BadBlockRing {
            format: Option<PcmFormat>,
            bad_sample: f32,
        }
        impl AudioRing for BadBlockRing {
            fn accept_init(&mut self, ring: &AudioRingInit, _expected_handle: u64) -> Result<PcmFormat, RingError> {
                let fmt = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|_| RingError::InvalidParam("ch"))?;
                self.format = Some(fmt);
                Ok(fmt)
            }
            fn read_block<'a>(
                &mut self,
                _offset_bytes: u32,
                _frames: u32,
                _pts_us: i64,
                out: &'a mut Vec<f32>,
            ) -> Result<ValidatedPcmBlock<'a>, RingError> {
                let fmt = self.format.expect("init");
                out.clear();
                out.resize(usize::from(fmt.channels()) * 4, 0.1);
                out[0] = self.bad_sample;
                ValidatedPcmBlock::validate(fmt, out).map_err(|_| RingError::NonFiniteSample)
            }
            fn reset_pts(&mut self) {}
        }

        // 1. Canaux hors 1..=8 (0 et 9) dans AudioRingInit.
        for bad_ch in [0u8, 9] {
            let init = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
                epoch: 1,
                handle: 42,
                capacity_bytes: AUDIO_RING_CAPACITY_BYTES,
                sample_rate: 48_000,
                channels: bad_ch,
                decoder: "mock".to_string(),
            }));
            let peer = MockAudioPeer::new([init]);
            let stopped = Arc::clone(&peer.stopped);
            let ring = BadBlockRing { format: None, bad_sample: 0.0 };
            let mut pipeline = AudioPipeline::from_parts(peer, ring, 42, open_mock_output, 0, false);
            assert_eq!(pipeline.poll(&dummy_file()), Err(ErrorKind::AudioStopped));
            assert!(stopped.load(Ordering::Acquire), "B7 : fils arrete pour canaux={bad_ch}");
        }

        // 2. Blocs PCM avec NaN, +Inf, -Inf.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let peer = MockAudioPeer::new([ring_init(1), block_ready(1, 0, 4, 0)]);
            let stopped = Arc::clone(&peer.stopped);
            let ring = BadBlockRing { format: None, bad_sample: bad };
            let mut pipeline = AudioPipeline::from_parts(peer, ring, 42, open_mock_output, 0, false);
            assert_eq!(pipeline.poll(&dummy_file()), Err(ErrorKind::AudioStopped));
            assert!(stopped.load(Ordering::Acquire), "B7 : fils arrete pour echantillon {bad:?}");
        }

        // 3. Le principal reste vivant et peut reouvrir un pipeline sain.
        let captured = Arc::new(Mutex::new(Vec::new()));
        let mut healthy = recording_pipeline([ring_init(1), block_ready(1, 0, 8, 0)], &captured);
        healthy.poll(&dummy_file()).expect("B7 : principal reste vivant");
        assert_eq!(captured.lock().expect("samples").len(), 16);
    }

    #[test]
    fn son_pr3_bypass_stereo_bit_exact_et_bascule_limiteur_horloge_et_eos() {
        // Point 2, 3, 5 :
        // - Stéréo mode nuit coupé : sortie bit-exacte, limiteur court-circuité.
        // - Passage court-circuit -> mode nuit (limiteur) -> court-circuit :
        //   sans claquement, sans trame perdue ni répétée, horloge exacte.
        // - EOS : flush des dernières trames du limiteur ; seek / set_rate : reset.
        struct SineRing {
            format: Option<PcmFormat>,
            phase: usize,
            amp: f32,
        }
        impl AudioRing for SineRing {
            fn accept_init(&mut self, ring: &AudioRingInit, _expected_handle: u64) -> Result<PcmFormat, RingError> {
                let fmt = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|_| RingError::InvalidParam("ch"))?;
                self.format = Some(fmt);
                Ok(fmt)
            }
            fn read_block<'a>(
                &mut self,
                _offset_bytes: u32,
                frames: u32,
                _pts_us: i64,
                out: &'a mut Vec<f32>,
            ) -> Result<ValidatedPcmBlock<'a>, RingError> {
                let fmt = self.format.expect("init");
                let ch = usize::from(fmt.channels());
                out.clear();
                out.reserve(frames as usize * ch);
                for _ in 0..frames {
                    let s = self.amp * (2.0 * std::f32::consts::PI * 220.0 * self.phase as f32 / 48_000.0).sin();
                    for _ in 0..ch {
                        out.push(s);
                    }
                    self.phase += 1;
                }
                ValidatedPcmBlock::validate(fmt, out).map_err(|_| RingError::NonFiniteSample)
            }
            fn reset_pts(&mut self) {}
        }

        // 1. Stéréo par défaut (réglages coupés) : strictement bit-exact.
        let block_frames = 512u32;
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = MockAudioPeer::new([ring_init(1), block_ready(1, 0, block_frames, 0)]);
        let ring = SineRing { format: None, phase: 0, amp: 0.75 };
        let mut pipeline = AudioPipeline::from_parts_with_stop(
            peer,
            ring,
            42,
            Box::new(move || Ok(RecordingOutput { samples: Arc::clone(&sink) })),
            0,
            false,
            Arc::new(StopGate::new()),
            100,
        );
        pipeline.poll(&dummy_file()).expect("poll stereo bypass");
        let got = captured.lock().unwrap().clone();
        assert_eq!(got.len(), block_frames as usize * 2);
        for i in 0..block_frames as usize {
            let expected = 0.75 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin();
            assert_eq!(got[i * 2].to_bits(), expected.to_bits(), "stéréo par défaut non bit-exact à {i}");
            assert_eq!(got[i * 2 + 1].to_bits(), expected.to_bits());
        }

        // 2. Bascule court-circuit -> mode nuit (limiteur) -> court-circuit -> mode nuit + EOS flush.
        let total_blocks = 12usize;
        let bf = 1024u32;
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        struct QueuePeer {
            q: Arc<Mutex<VecDeque<ChildEvent>>>,
        }
        impl AudioPeer for QueuePeer {
            fn next_event(&mut self, _wait: Duration) -> Option<ChildEvent> {
                self.q.lock().unwrap().pop_front()
            }
            fn open(&mut self, _f: &File, _e: u32, _s: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn seek(&mut self, _e: u32, _m: SeekMode, _t: i64) -> Result<(), SendError> {
                Ok(())
            }
            fn send(&mut self, _m: Message) -> Result<(), SendError> {
                Ok(())
            }
            fn stop(&mut self) {}
        }
        struct ClockRecordingOutput {
            samples: Arc<Mutex<Vec<f32>>>,
            played: Arc<AtomicU64>,
        }
        impl AudioOutput for ClockRecordingOutput {
            fn sample_rate(&self) -> u32 {
                48_000
            }
            fn channels(&self) -> u8 {
                2
            }
            fn push_interleaved(&mut self, samples: &[f32]) -> Result<usize, PcmError> {
                self.samples.lock().unwrap().extend_from_slice(samples);
                Ok(samples.len())
            }
            fn pause(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn play(&mut self) -> Result<(), AudioOutputError> {
                Ok(())
            }
            fn clear(&mut self) {}
            fn stop(&mut self) {}
            fn is_device_lost(&self) -> bool {
                false
            }
            fn check_and_recover(&mut self) -> Result<bool, AudioOutputError> {
                Ok(false)
            }
            fn frames_played(&self) -> u64 {
                self.played.load(Ordering::Acquire)
            }
            fn queued_samples(&self) -> usize {
                let pushed_frames = self.samples.lock().unwrap().len() / 2;
                pushed_frames.saturating_sub(self.played.load(Ordering::Acquire) as usize) * 2
            }
            fn clock_snapshot(&self) -> (u64, u64) {
                (self.played.load(Ordering::Acquire), 0)
            }
        }

        let captured3 = Arc::new(Mutex::new(Vec::new()));
        let sink3 = Arc::clone(&captured3);
        let played3 = Arc::new(AtomicU64::new(0));
        let played3_out = Arc::clone(&played3);
        let mut p3 = AudioPipeline::from_parts_with_stop(
            QueuePeer { q: Arc::clone(&queue) },
            SineRing { format: None, phase: 0, amp: 0.95 },
            42,
            Box::new(move || {
                Ok(ClockRecordingOutput { samples: Arc::clone(&sink3), played: Arc::clone(&played3_out) })
            }),
            0,
            false,
            Arc::new(StopGate::new()),
            100,
        );
        queue.lock().unwrap().push_back(ring_init(1));
        p3.poll(&dummy_file()).unwrap();

        for b in 0..total_blocks {
            if b == 2 || b == 10 {
                p3.set_processing(AudioProcessing {
                    night_mode: true,
                    night_strength: utsushi_audio::NightStrength::Medium,
                    ..AudioProcessing::default()
                });
            } else if b == 5 {
                p3.set_processing(AudioProcessing::default());
            }
            let pts = (b as i64 * i64::from(bf)) * 1_000_000 / 48_000;
            queue.lock().unwrap().push_back(block_ready(1, 0, bf, pts));
            p3.poll(&dummy_file()).unwrap();

            // Vérifie l'horloge : à chaque instant, si la sortie a joué N trames,
            // clock_position_us == N * 1_000_000 / 48_000 (zéro saut de 3 ms).
            let pushed_frames = (captured3.lock().unwrap().len() / 2) as u64;
            played3.store(pushed_frames, Ordering::Release);
            let clock = p3.clock_position_us().expect("horloge active");
            let expected_us = (pushed_frames as i64) * 1_000_000 / 48_000;
            assert!((clock - expected_us).abs() <= 1, "bloc {b} : horloge décalée ({clock} us vs {expected_us} us)");
        }

        // Avant EOS, le limiteur retient encore ~151 trames en mémoire tampon.
        let before_eos_frames = captured3.lock().unwrap().len() / 2;
        assert!(before_eos_frames < total_blocks * bf as usize, "le limiteur doit encore retenir des trames avant EOS");

        // EOS : flush des dernières trames du limiteur.
        queue.lock().unwrap().push_back(ChildEvent::Message(Message::Eos { epoch: 1 }));
        p3.poll(&dummy_file()).unwrap();
        let after_eos_frames = captured3.lock().unwrap().len() / 2;
        assert_eq!(
            after_eos_frames,
            total_blocks * bf as usize,
            "EOS doit vidanger exactement toutes les trames du limiteur (zéro perdue, zéro répétée)"
        );

        // clock_finished() reste faux tant que les trames vidangées ne sont pas jouées, puis vrai.
        assert!(!p3.clock_finished(), "clock_finished doit attendre la lecture de la queue du limiteur");
        played3.store(after_eos_frames as u64, Ordering::Release);
        assert!(p3.clock_finished(), "clock_finished doit passer vrai une fois la queue jouée");

        // Vérifie absence de claquement sur toute la sortie.
        let out_all = captured3.lock().unwrap();
        let frames_out = out_all.as_chunks::<2>().0;
        let max_delta = frames_out
            .iter()
            .zip(frames_out.iter().skip(1))
            .map(|(a, b)| (b[0] - a[0]).abs().max((b[1] - a[1]).abs()))
            .fold(0.0f32, f32::max);
        assert!(max_delta < 0.05, "claquement détecté dans AudioPipeline : max_delta = {max_delta:.4}");

        // 3. Seek et changement de vitesse remettent le limiteur à zéro proprement.
        p3.set_rate(150);
        assert!(!p3.limiter_engaged);
        p3.seek(0).unwrap();
        assert!(!p3.limiter_engaged);
    }

    #[test]
    fn son_pr3_51_limiteur_remplace_soft_clip_et_voix_claires_rampe() {
        // Point 1 et 5 : en 5.1, le limiteur vraie crête (-1 dBTP) remplace soft_clip même réglages coupés,
        // et Voix claires renforce le canal central sans dépasser -1 dBTP.
        struct Center51Ring {
            format: Option<PcmFormat>,
            phase: usize,
        }
        impl AudioRing for Center51Ring {
            fn accept_init(&mut self, ring: &AudioRingInit, _expected_handle: u64) -> Result<PcmFormat, RingError> {
                let fmt = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|_| RingError::InvalidParam("ch"))?;
                self.format = Some(fmt);
                Ok(fmt)
            }
            fn read_block<'a>(
                &mut self,
                _offset_bytes: u32,
                frames: u32,
                _pts_us: i64,
                out: &'a mut Vec<f32>,
            ) -> Result<ValidatedPcmBlock<'a>, RingError> {
                let fmt = self.format.expect("init");
                out.clear();
                out.reserve(frames as usize * 6);
                for _ in 0..frames {
                    let s = 0.85 * (2.0 * std::f32::consts::PI * 440.0 * self.phase as f32 / 48_000.0).sin();
                    out.extend_from_slice(&[s, s, s, 0.0, 0.5 * s, 0.5 * s]);
                    self.phase += 1;
                }
                ValidatedPcmBlock::validate(fmt, out).map_err(|_| RingError::NonFiniteSample)
            }
            fn reset_pts(&mut self) {}
        }

        let init_51 = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: AUDIO_RING_CAPACITY_BYTES,
            sample_rate: 48_000,
            channels: 6,
            decoder: "mock".to_string(),
        }));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = MockAudioPeer::new([
            init_51,
            block_ready(1, 0, 2048, 0),
            block_ready(1, 0, 2048, 42_666),
            ChildEvent::Message(Message::Eos { epoch: 1 }),
        ]);
        let mut p = AudioPipeline::from_parts_with_stop(
            peer,
            Center51Ring { format: None, phase: 0 },
            42,
            Box::new(move || Ok(RecordingOutput { samples: Arc::clone(&sink) })),
            0,
            false,
            Arc::new(StopGate::new()),
            100,
        );
        p.set_processing(AudioProcessing { clear_voices: true, clear_voices_db: 4, ..AudioProcessing::default() });
        p.poll(&dummy_file()).unwrap();
        let samples = captured.lock().unwrap();
        assert_eq!(samples.len(), 4096 * 2, "toutes les trames 5.1 doivent sortir après EOS");
        let max_abs = samples.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        // -1,0 dBTP = 10^(-1/20) ~= 0,8913 ; soft_clip aurait laissé monter au-delà de 0,98.
        assert!(max_abs <= 0.892, "le limiteur -1 dBTP doit borner les pics 5.1, mesuré {max_abs:.4}");
    }

    #[test]
    fn son_pr3_51_reglages_coupes_limiteur_remplace_soft_clip_et_zero_alloc_flush() {
        // Points 5 et 6 : réglages coupés par défaut (`AudioProcessing::default()`), en 5.1 le limiteur
        // vraie crête (-1,0 dBTP) remplace `soft_clip`, et `limiter_flush_scratch` est pré-alloué dès
        // `AudioRingInit` sans aucune réallocation lors de la vidange EOS.
        struct Loud51Ring {
            format: Option<PcmFormat>,
            phase: usize,
        }
        impl AudioRing for Loud51Ring {
            fn accept_init(&mut self, ring: &AudioRingInit, _expected_handle: u64) -> Result<PcmFormat, RingError> {
                let fmt = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|_| RingError::InvalidParam("ch"))?;
                self.format = Some(fmt);
                Ok(fmt)
            }
            fn read_block<'a>(
                &mut self,
                _offset_bytes: u32,
                frames: u32,
                _pts_us: i64,
                out: &'a mut Vec<f32>,
            ) -> Result<ValidatedPcmBlock<'a>, RingError> {
                let fmt = self.format.expect("init");
                out.clear();
                out.reserve(frames as usize * 6);
                for _ in 0..frames {
                    let s = 0.9 * (2.0 * std::f32::consts::PI * 440.0 * self.phase as f32 / 48_000.0).sin();
                    out.extend_from_slice(&[s, s, s, 0.0, 0.5 * s, 0.5 * s]);
                    self.phase += 1;
                }
                ValidatedPcmBlock::validate(fmt, out).map_err(|_| RingError::NonFiniteSample)
            }
            fn reset_pts(&mut self) {}
        }

        let init_51 = ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 42,
            capacity_bytes: AUDIO_RING_CAPACITY_BYTES,
            sample_rate: 48_000,
            channels: 6,
            decoder: "mock".to_string(),
        }));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let peer = MockAudioPeer::new([init_51]);
        let mut p = AudioPipeline::from_parts_with_stop(
            peer,
            Loud51Ring { format: None, phase: 0 },
            42,
            Box::new(move || Ok(RecordingOutput { samples: Arc::clone(&sink) })),
            0,
            false,
            Arc::new(StopGate::new()),
            100,
        );
        // Aucun réglage activé : AudioProcessing::default().
        p.poll(&dummy_file()).unwrap();
        let cap_after_init = p.limiter_flush_scratch.capacity();
        assert!(
            cap_after_init >= 151 * 2,
            "limiter_flush_scratch doit être pré-alloué dès AudioRingInit (capacité {cap_after_init})"
        );

        // Envoi des blocs + EOS sur un pipeline complet.
        let captured2 = Arc::new(Mutex::new(Vec::new()));
        let sink2 = Arc::clone(&captured2);
        let peer2 = MockAudioPeer::new([
            ChildEvent::Message(Message::AudioRingInit(AudioRingInit {
                epoch: 1,
                handle: 42,
                capacity_bytes: AUDIO_RING_CAPACITY_BYTES,
                sample_rate: 48_000,
                channels: 6,
                decoder: "mock".to_string(),
            })),
            block_ready(1, 0, 2048, 0),
            ChildEvent::Message(Message::Eos { epoch: 1 }),
        ]);
        let mut p2 = AudioPipeline::from_parts_with_stop(
            peer2,
            Loud51Ring { format: None, phase: 0 },
            42,
            Box::new(move || Ok(RecordingOutput { samples: Arc::clone(&sink2) })),
            0,
            false,
            Arc::new(StopGate::new()),
            100,
        );
        p2.poll(&dummy_file()).unwrap();
        assert_eq!(
            p2.limiter_flush_scratch.capacity(),
            cap_after_init,
            "aucune réallocation attendue sur limiter_flush_scratch lors de EOS"
        );
        let samples = captured2.lock().unwrap();
        assert_eq!(samples.len(), 2048 * 2);
        let max_abs = samples.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(max_abs <= 0.892, "en 5.1 réglages coupés, le limiteur -1 dBTP doit borner les pics ({max_abs:.4})");
    }
}
