//! Mesure de sonie EBU R128 et vraie crête sur le downmix neutre (#7).
//!
//! - Fichier de moins de 7 minutes : mesure intégrale sur tout le flux.
//! - Au-delà de 7 minutes : 40 fenêtres de 10 s réparties sur le fichier.
//! - Si le saut (seek) est impossible au-delà de 7 minutes (ou durée inconnue au-delà de 7 min) : aucune mesure
//!   (`Ok(None)`), ne jamais mesurer le début seul.
//! - Exécuté dans le second processus son confiné (`utsushi-audio --measure`), à priorité basse, mémoire bornée
//!   (Job Object 32 Mio), poignée en lecture seule, ni chemin ni réseau. Le principal revalide toutes les valeurs.
#![forbid(unsafe_code)]

use std::fs::File;
#[cfg(any(windows, target_os = "macos"))]
use std::path::Path;
#[cfg(any(windows, target_os = "macos"))]
use std::time::{Duration, Instant};

use ebur128::{EbuR128, Mode};
use utsushi_ipc::ErrorCode;
use utsushi_ipc::limits::{MAX_LOUDNESS_LUFS, MAX_TRUE_PEAK_DBTP, MIN_LOUDNESS_LUFS, MIN_TRUE_PEAK_DBTP};

use crate::decode::AudioDecoderSession;
use crate::downmix::Downmixer;
use crate::normalize::LoudnessMeasure;

/// Seuil de durée (7 minutes, en microsecondes) en dessous duquel le fichier est mesuré en entier.
pub const FULL_MEASURE_LIMIT_US: i64 = 7 * 60 * 1_000_000;
/// Nombre de fenêtres d'échantillonnage au-delà de 7 minutes.
pub const SAMPLE_WINDOW_COUNT: usize = 40;
/// Durée de chaque fenêtre d'échantillonnage (10 s, en microsecondes).
pub const SAMPLE_WINDOW_US: i64 = 10 * 1_000_000;

/// Revalide côté principal une mesure reçue par IPC (valeurs finies, bornes strictes `-70..=0` LUFS et `-90..=+20` dBTP).
#[must_use]
pub fn revalidate_measure(integrated_lufs: f32, true_peak_dbtp: f32) -> Option<LoudnessMeasure> {
    let valid = integrated_lufs.is_finite()
        && true_peak_dbtp.is_finite()
        && (MIN_LOUDNESS_LUFS..=MAX_LOUDNESS_LUFS).contains(&integrated_lufs)
        && (MIN_TRUE_PEAK_DBTP..=MAX_TRUE_PEAK_DBTP).contains(&true_peak_dbtp);
    valid.then_some(LoudnessMeasure { integrated_lufs, true_peak_dbtp })
}

/// Calcule les 40 instants de départ (en microsecondes) des fenêtres de 10 s réparties sur `duration_us`.
/// Chaque fenêtre est centrée dans sa tranche de `duration_us / 40` afin de couvrir uniformément le programme
/// sans sur-représenter la toute première ni la toute dernière seconde.
#[must_use]
pub fn window_starts_us(duration_us: i64) -> [i64; SAMPLE_WINDOW_COUNT] {
    let max_start = duration_us.saturating_sub(SAMPLE_WINDOW_US).max(0);
    let mut starts = [0i64; SAMPLE_WINDOW_COUNT];
    let count = SAMPLE_WINDOW_COUNT as i128;
    let dur = i128::from(duration_us.max(0));
    let win = i128::from(SAMPLE_WINDOW_US);
    for (i, slot) in starts.iter_mut().enumerate() {
        let center = (2 * i as i128 + 1) * dur / (2 * count);
        let start = (center - win / 2).clamp(0, i128::from(max_start));
        *slot = start as i64;
    }
    starts
}

/// Ouvre `file` (poignée en lecture seule, sans chemin) et mesure son volume selon les règles de #7.
pub fn measure_file(file: File, track_id: Option<u32>) -> Result<Option<LoudnessMeasure>, ErrorCode> {
    let mut session = AudioDecoderSession::open_track(file, 0, track_id)?;
    measure_session(&mut session)
}

/// Mesure la sonie et la vraie crête d'une session déjà ouverte (intégrale sous 7 min, 40 fenêtres de 10 s au-delà).
/// Retourne `Ok(None)` si le fichier dépasse 7 min et que le saut est impossible, ou si le flux est silencieux/hors bornes.
pub fn measure_session(session: &mut AudioDecoderSession) -> Result<Option<LoudnessMeasure>, ErrorCode> {
    match session.duration_us() {
        Some(duration_us) if duration_us > FULL_MEASURE_LIMIT_US => {
            if !session.is_seekable() {
                return Ok(None);
            }
            measure_session_windowed(session, duration_us)
        }
        _ => measure_session_bounded_full(session, Some(FULL_MEASURE_LIMIT_US)),
    }
}

/// Mesure intégrale sans échantillonnage (référence pour comparer l'erreur d'échantillonnage sur des fichiers > 7 min).
pub fn measure_session_full(session: &mut AudioDecoderSession) -> Result<Option<LoudnessMeasure>, ErrorCode> {
    measure_session_bounded_full(session, None)
}

fn measure_session_bounded_full(
    session: &mut AudioDecoderSession,
    max_duration_us: Option<i64>,
) -> Result<Option<LoudnessMeasure>, ErrorCode> {
    let sample_rate = session.sample_rate();
    let channels = session.channels();
    let mut meter = new_meter(sample_rate)?;
    let downmixer = new_neutral_downmixer(channels)?;
    let max_frames = max_duration_us.map(|us| frames_for_us(us, sample_rate));

    let mut raw = Vec::new();
    let mut stereo = Vec::new();
    let mut total_frames = 0u64;

    while let Some((frames, _pts_us)) = session.next_block(&mut raw)? {
        total_frames = total_frames.saturating_add(u64::from(frames));
        if max_frames.is_some_and(|limit| total_frames > limit) {
            // Le fichier dépasse 7 min alors que sa durée n'était pas annoncée (ou sous-estimée) :
            // ne jamais mesurer le début seul.
            return Ok(None);
        }
        to_stereo_neutral(&raw, channels, downmixer.as_ref(), &mut stereo)?;
        meter.add_frames_f32(&stereo).map_err(|_| ErrorCode::Internal)?;
    }

    Ok(finalize_meter(&meter))
}

fn measure_session_windowed(
    session: &mut AudioDecoderSession,
    duration_us: i64,
) -> Result<Option<LoudnessMeasure>, ErrorCode> {
    let sample_rate = session.sample_rate();
    let channels = session.channels();
    let mut meter = new_meter(sample_rate)?;
    let downmixer = new_neutral_downmixer(channels)?;
    let window_frames = frames_for_us(SAMPLE_WINDOW_US, sample_rate);
    let starts = window_starts_us(duration_us);

    let mut raw = Vec::new();
    let mut stereo = Vec::new();
    let mut advanced_windows = 0usize;

    for (idx, start_us) in starts.into_iter().enumerate() {
        if session.seek(start_us).is_err() {
            // Saut impossible au-delà de 7 min : aucune mesure (ne jamais mesurer le début seul).
            return Ok(None);
        }
        // Si le démultiplexeur accepte `seek` sans avancer réellement vers la cible (ex. index absent),
        // on refuse plutôt que de remesurer le début du fichier.
        if start_us >= 60_000_000 && session.position_us() < start_us / 4 {
            return Ok(None);
        }

        let mut read_frames = 0u64;
        while read_frames < window_frames {
            let Some((frames, _pts_us)) = session.next_block(&mut raw)? else {
                break;
            };
            let need = (window_frames - read_frames).min(u64::from(frames)) as usize;
            let sample_count = need * usize::from(channels);
            to_stereo_neutral(&raw[..sample_count], channels, downmixer.as_ref(), &mut stereo)?;
            meter.add_frames_f32(&stereo).map_err(|_| ErrorCode::Internal)?;
            read_frames = read_frames.saturating_add(need as u64);
        }
        if idx > 0 && read_frames > 0 {
            advanced_windows += 1;
        }
    }

    if advanced_windows < SAMPLE_WINDOW_COUNT / 2 {
        return Ok(None);
    }

    Ok(finalize_meter(&meter))
}

fn new_meter(sample_rate: u32) -> Result<EbuR128, ErrorCode> {
    // `Mode::HISTOGRAM` borne la mémoire d'ebur128 à une taille constante (~8 Ko) quelle que soit la durée.
    EbuR128::new(2, sample_rate, Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM).map_err(|_| ErrorCode::UnsupportedAudio)
}

fn new_neutral_downmixer(channels: u8) -> Result<Option<Downmixer>, ErrorCode> {
    match channels {
        1 | 2 => Ok(None),
        6 | 8 => Downmixer::new(channels).map(Some).map_err(|_| ErrorCode::UnsupportedAudio),
        _ => Err(ErrorCode::UnsupportedAudio),
    }
}

/// Convertit un bloc PCM entrelacé vers le downmix stéréo neutre (identique à la chaîne de lecture vers sortie stéréo :
/// mono dupliqué sur L et R, stéréo inchangé, 5.1/7.1 par matrice BS.775 sans renfort central ni écrêtage).
fn to_stereo_neutral(
    input: &[f32],
    channels: u8,
    downmixer: Option<&Downmixer>,
    out: &mut Vec<f32>,
) -> Result<(), ErrorCode> {
    out.clear();
    let ch = usize::from(channels);
    if !input.len().is_multiple_of(ch) || input.iter().any(|s| !s.is_finite()) {
        return Err(ErrorCode::CorruptMedia);
    }
    match channels {
        1 => {
            out.reserve(input.len() * 2);
            for &s in input {
                out.push(s);
                out.push(s);
            }
            Ok(())
        }
        2 => {
            out.extend_from_slice(input);
            Ok(())
        }
        6 | 8 => {
            let dm = downmixer.ok_or(ErrorCode::Internal)?;
            dm.process_interleaved_unclipped(input, out).map_err(|_| ErrorCode::CorruptMedia)
        }
        _ => Err(ErrorCode::UnsupportedAudio),
    }
}

fn frames_for_us(us: i64, sample_rate: u32) -> u64 {
    ((u128::from(us.max(0) as u64) * u128::from(sample_rate)) / 1_000_000) as u64
}

fn finalize_meter(meter: &EbuR128) -> Option<LoudnessMeasure> {
    let lufs = meter.loudness_global().ok()?;
    if !lufs.is_finite() {
        return None;
    }
    let tp_lin = (0..2).map(|c| meter.true_peak(c).unwrap_or(0.0)).fold(0.0f64, f64::max);
    if !tp_lin.is_finite() {
        return None;
    }
    let tp_dbtp = if tp_lin > 0.0 { 20.0 * tp_lin.log10() } else { f64::from(MIN_TRUE_PEAK_DBTP) };
    revalidate_measure(lufs as f32, tp_dbtp as f32)
}

/// Lance un second processus `utsushi-audio --measure` confiné (AppContainer `utsushi.audio`, `Policies::STRICT`,
/// Job Object 32 Mio, priorité basse) pour mesurer le volume de `file` (poignée en lecture seule, sans chemin).
/// Retourne `None` en cas d'échec, de mesure hors bornes ou de délai dépassé (> 30 s).
#[cfg(windows)]
pub fn measure_file_confined(
    supervisor: &utsushi_process::Supervisor,
    audio_exe: &Path,
    file: &File,
    track_id: Option<u32>,
    timeout: Duration,
) -> Option<LoudnessMeasure> {
    use utsushi_ipc::limits::AUDIO_MEASURE_TIMEOUT;
    use utsushi_ipc::{Message, Peer, Role};
    use utsushi_process::{AppContainerProfile, ChildSpec, Confinement, Event, Policies, Timeouts};

    let budget = timeout.min(AUDIO_MEASURE_TIMEOUT);
    let timeouts =
        Timeouts { handshake: budget.min(Timeouts::default().handshake), audio_measure: budget, ..Timeouts::default() };
    let spec = ChildSpec {
        exe: audio_exe.to_path_buf(),
        args: vec!["--measure".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };

    let mut child = supervisor.spawn(&spec, Peer::AudioMeasure, timeouts).ok()?;
    let deadline = Instant::now() + budget;

    // 1. Attendre Hello(Audio).
    let hello_wait = deadline.saturating_duration_since(Instant::now());
    match child.next_event(hello_wait)? {
        Event::Message(Message::Hello { role: Role::Audio }) => {}
        _ => {
            child.stop();
            return None;
        }
    }

    // 2. Envoyer MeasureAudio (poignée RO dupliquée, sans chemin).
    if child.open_measure(file, 1, track_id).is_err() {
        child.stop();
        return None;
    }

    // 3. Attendre AudioLoudness dans le budget restant (<= 30 s) et revalider côté principal.
    let remaining = deadline.saturating_duration_since(Instant::now());
    let result = match child.next_event(remaining)? {
        Event::Message(Message::AudioLoudness { epoch: 1, integrated_lufs, true_peak_dbtp }) => {
            revalidate_measure(integrated_lufs, true_peak_dbtp)
        }
        _ => None,
    };
    child.stop();
    result
}

/// Variante macOS (Seatbelt `ChildRole::Audio`, priorité basse côté fils).
#[cfg(target_os = "macos")]
pub fn measure_file_confined(
    supervisor: &utsushi_process::Supervisor,
    audio_exe: &Path,
    file: &File,
    track_id: Option<u32>,
    timeout: Duration,
) -> Option<LoudnessMeasure> {
    use utsushi_ipc::limits::AUDIO_MEASURE_TIMEOUT;
    use utsushi_ipc::{Message, Peer, Role};
    use utsushi_process::{ChildRole, ChildSpec, Event, Timeouts};

    let budget = timeout.min(AUDIO_MEASURE_TIMEOUT);
    let timeouts =
        Timeouts { handshake: budget.min(Timeouts::default().handshake), audio_measure: budget, ..Timeouts::default() };
    let spec = ChildSpec { exe: audio_exe.to_path_buf(), args: vec!["--measure".into()], role: ChildRole::Audio };

    let mut child = supervisor.spawn(&spec, Peer::AudioMeasure, timeouts).ok()?;
    let deadline = Instant::now() + budget;

    let hello_wait = deadline.saturating_duration_since(Instant::now());
    match child.next_event(hello_wait)? {
        Event::Message(Message::Hello { role: Role::Audio }) => {}
        _ => {
            child.stop();
            return None;
        }
    }

    if child.open_measure(file, 1, track_id).is_err() {
        child.stop();
        return None;
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    let result = match child.next_event(remaining)? {
        Event::Message(Message::AudioLoudness { epoch: 1, integrated_lufs, true_peak_dbtp }) => {
            revalidate_measure(integrated_lufs, true_peak_dbtp)
        }
        _ => None,
    };
    child.stop();
    result
}
