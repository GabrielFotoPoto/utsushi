//! Socle du décodage audio confiné et sortie WASAPI (lot son S.1 / S.2, `docs/LOT-SON.md`).
//!
//! - [`ring`] : tampon circulaire PCM f32 anonyme en mémoire partagée Windows (lecture seule côté principal,
//!   revalidation stricte des bornes, `NaN`/`Inf` et monotonicité des PTS).
//! - [`decode`] et [`mft_aac`] : décodeurs Symphonia (FLAC, Vorbis, WAV/PCM, MP3) et MFT AAC Microsoft
//!   (<= 2 canaux, liste blanche stricte) dans le fils confiné AppContainer `utsushi.audio`.
//! - [`resample`] et [`output`] : rééchantillonnage `rubato` et sortie WASAPI partagée `cpal` côté principal.
//! - [`child_main`] : boucle du processus fils `utsushi-audio.exe` confiné sous AppContainer `utsushi.audio`.
#![cfg(windows)]

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("la feature test-hooks de utsushi-audio est interdite en release");

pub mod child_main;
pub mod decode;
pub mod mft_aac;
pub mod output;
pub mod resample;
pub mod ring;

pub use decode::AudioDecoderSession;
pub use output::{AudioOutputError, WasapiOutput};
pub use resample::{PcmResampler, ResampleError};
pub use ring::{PcmRingReader, PcmRingWriter, RingError};
