//! Socle du décodage audio confiné et sortie WASAPI (lot son S.1 / S.2, `docs/LOT-SON.md`).
//!
//! - [`pcm`] : frontière PCM validée (fréquence/canaux bornés, rejet strict de `NaN`/`Inf` avant `rubato`/`cpal`).
//! - [`ring`] : tampon circulaire PCM f32 anonyme en mémoire partagée (lecture seule côté principal,
//!   revalidation stricte des bornes, `NaN`/`Inf` et monotonicité des PTS).
//! - [`decode`] et [`mft_aac`] : décodeurs Symphonia (FLAC, Vorbis, WAV/PCM, MP3) et MFT AAC Microsoft
//!   (1, 2 ou 6 canaux, liste blanche stricte) dans le fils confiné AppContainer `utsushi.audio`.
//! - [`ac3`] : AC-3 / E-AC-3 par `oxideav-ac3` (fork miroir figé), avec garde-fous (paquet, fréquence, canaux).
//! - [`resample`] et [`output`] : rééchantillonnage `rubato` et sortie WASAPI partagée `cpal` côté principal.
//! - [`child_main`] : boucle du processus fils `utsushi-audio.exe` confiné sous AppContainer `utsushi.audio`.
//!
//! Sur macOS (`docs/LOT-MACOS.md`, M.10) : profil Seatbelt audio au lieu d'AppContainer, AAC par AudioToolbox
//! (`audio_toolbox_aac`) au lieu de la MFT, et `cpal` sort par CoreAudio ; [`WasapiOutput`] y garde son nom.

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("la feature test-hooks de utsushi-audio est interdite en release");

pub mod ac3;
#[cfg(target_os = "macos")]
pub mod audio_toolbox_aac;
pub mod avi;
mod avi_aac;
#[cfg(any(windows, target_os = "macos"))]
pub mod child_main;
pub mod decode;
pub mod downmix;
pub mod equalizer;
mod id3_skip;
pub mod limiter;
pub mod measure;
#[cfg(windows)]
pub mod mft_aac;
mod mp4_mask;
pub mod night;
pub mod normalize;
#[cfg(any(windows, target_os = "macos"))]
pub mod output;
pub mod pcm;
pub mod replaygain;
#[cfg(any(windows, target_os = "macos"))]
pub mod resample;
#[cfg(any(windows, target_os = "macos"))]
pub mod ring;
pub mod stretch;
#[cfg(windows)]
mod watchdog;

pub use decode::{AudioDecoderSession, STREAM_BLOCK_FRAMES};

/// Code de sortie du fils audio dont le décodeur du système ne rend pas la main (voir `watchdog.rs`).
pub const EXIT_DECODER_STUCK: u32 = 5;
pub use downmix::{
    CENTER_BOOST_DEFAULT_DB, CENTER_BOOST_MAX_DB, CENTER_BOOST_MIN_DB, Downmixer, downmix_to_stereo,
    is_supported_channel_count, soft_clip,
};
pub use equalizer::{EQ_BAND_FREQUENCIES_HZ, EQ_BANDS, EQ_MAX_GAIN_DB, Equalizer, EqualizerPreset};
pub use limiter::{DEFAULT_CEILING_DBTP, DEFAULT_LOOKAHEAD_MS, TruePeakLimiter};
pub use measure::{
    FULL_MEASURE_LIMIT_US, MeasureSource, SAMPLE_WINDOW_COUNT, SAMPLE_WINDOW_US, measure_file, measure_session,
    measure_session_full, measure_session_with_source, revalidate_measure, window_starts_us,
};
#[cfg(any(windows, target_os = "macos"))]
pub use measure::{measure_file_confined, measure_file_confined_cancellable};
pub use night::{MAX_MAKEUP_DB, NightCompressor, NightStrength};
pub use normalize::{DEFAULT_TARGET_LUFS, LoudnessMeasure, NormalizationGain, normalization_gain_db};
#[cfg(any(windows, target_os = "macos"))]
pub use output::{AudioOutputError, MAX_OUTPUT_LATENCY_US, StopGate, WasapiOutput};
pub use pcm::{PcmError, PcmFormat, ValidatedPcmBlock};
#[cfg(any(windows, target_os = "macos"))]
pub use resample::{PcmResampler, ResampleError};
#[cfg(any(windows, target_os = "macos"))]
pub use ring::{PcmRingReader, PcmRingWriter, RingError};
pub use stretch::TimeStretch;
