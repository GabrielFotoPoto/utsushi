//! Socle du décodage audio confiné et sortie WASAPI (lot son S.1 / S.2, `docs/LOT-SON.md`).
//!
//! - [`pcm`] : frontière PCM validée (fréquence/canaux bornés, rejet strict de `NaN`/`Inf` avant `rubato`/`cpal`).
//! - [`ring`] : tampon circulaire PCM f32 anonyme en mémoire partagée Windows (lecture seule côté principal,
//!   revalidation stricte des bornes, `NaN`/`Inf` et monotonicité des PTS).
//! - [`decode`] et [`mft_aac`] : décodeurs Symphonia (FLAC, Vorbis, WAV/PCM, MP3) et MFT AAC Microsoft
//!   (<= 2 canaux, liste blanche stricte) dans le fils confiné AppContainer `utsushi.audio`.
//! - [`ac3`] : AC-3 / E-AC-3 par `oxideav-ac3` (fork miroir figé), avec garde-fous (paquet, fréquence, canaux).
//! - [`resample`] et [`output`] : rééchantillonnage `rubato` et sortie WASAPI partagée `cpal` côté principal.
//! - [`child_main`] : boucle du processus fils `utsushi-audio.exe` confiné sous AppContainer `utsushi.audio`.

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("la feature test-hooks de utsushi-audio est interdite en release");

pub mod ac3;
pub mod avi;
#[cfg(windows)]
pub mod child_main;
pub mod decode;
pub mod downmix;
#[cfg(windows)]
pub mod mft_aac;
#[cfg(windows)]
pub mod output;
pub mod pcm;
#[cfg(windows)]
pub mod resample;
#[cfg(windows)]
pub mod ring;

pub use decode::{AudioDecoderSession, STREAM_BLOCK_FRAMES};
pub use downmix::{Downmixer, downmix_to_stereo, is_supported_channel_count, soft_clip};
#[cfg(windows)]
pub use output::{AudioOutputError, MAX_OUTPUT_LATENCY_US, StopGate, WasapiOutput};
pub use pcm::{PcmError, PcmFormat, ValidatedPcmBlock};
#[cfg(windows)]
pub use resample::{PcmResampler, ResampleError};
#[cfg(windows)]
pub use ring::{PcmRingReader, PcmRingWriter, RingError};
