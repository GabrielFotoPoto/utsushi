//! Socle du décodage audio confiné (lot son S.1, `docs/LOT-SON.md`).
//!
//! - [`ring`] : tampon circulaire PCM f32 anonyme en mémoire partagée Windows (lecture seule côté principal,
//!   revalidation stricte des bornes, `NaN`/`Inf` et monotonicité des PTS).
//! - [`child_main`] : boucle du processus fils `utsushi-audio.exe` confiné sous AppContainer `utsushi.audio`.
#![cfg(windows)]

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("la feature test-hooks de utsushi-audio est interdite en release");

pub mod child_main;
pub mod ring;

pub use ring::{PcmRingReader, PcmRingWriter, RingError};
