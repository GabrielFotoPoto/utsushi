//! Tampon circulaire PCM f32 anonyme en mémoire partagée (lot son S.1).
//!
//! - Le **principal** crée la section anonyme et la mappe en **lecture seule** (`ring/windows.rs`, `ring/macos.rs`).
//! - Il la transmet au fils, qui l'ouvre en écriture : sous Windows par une poignée dupliquée avec le seul droit
//!   `FILE_MAP_WRITE` (`Supervisor::spawn_with_section`), sur macOS par le canal du fils (`Launcher::supervise_audio`).
//! - Le principal n'importe jamais une section choisie par le fils : `accept_init` exige la poignée exacte
//!   qu'il a lui-même accordée, et `read_validated_block` recopie chaque bloc dans un tampon privé avant
//!   de vérifier que chaque échantillon est fini (`is_finite()`, rejet de tout `NaN`/`Inf`).
#![allow(unsafe_code)]

use std::fmt;
use std::io;

use utsushi_ipc::AudioRingInit;
use utsushi_ipc::limits::{MAX_AUDIO_BLOCK_FRAMES, MAX_AUDIO_RING_BYTES, MAX_POSITION_US};

use crate::pcm::{PcmError, PcmFormat, ValidatedPcmBlock};

#[cfg(target_os = "macos")]
#[path = "ring/macos.rs"]
mod section;
#[cfg(windows)]
#[path = "ring/windows.rs"]
mod section;

use section::{BorrowedSection, MappedSection, OwnedSection};

/// Erreur de création, de liaison ou de lecture d'un tampon circulaire PCM.
#[derive(Debug)]
pub enum RingError {
    /// Paramètre hors bornes du contrat IPC v4.
    InvalidParam(&'static str),
    /// Erreur système lors de la création ou du mappage de la section.
    Io(io::Error),
    /// La poignée annoncée dans `AudioRingInit` ne correspond pas à la section créée par le principal.
    UntrustedHandle,
    /// La capacité annoncée ou mappée ne correspond pas à la section engagée (C16).
    BackingTooSmall { expected: usize, actual: usize },
    /// Bloc hors limites ou mal aligné.
    OutOfBounds,
    /// Échantillon `NaN` ou infini détecté dans le bloc PCM (CS2).
    NonFiniteSample,
    /// Horodatage hors `[-MAX_POSITION_US, MAX_POSITION_US]` ou régression PTS.
    InvalidPts { pts_us: i64 },
}

impl fmt::Display for RingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RingError::InvalidParam(field) => write!(f, "paramètre audio hors bornes : {field}"),
            RingError::Io(err) => write!(f, "erreur mémoire partagée audio : {err}"),
            RingError::UntrustedHandle => f.write_str("poignée de section PCM non issue du principal rejetée"),
            RingError::BackingTooSmall { expected, actual } => {
                write!(f, "section PCM trop petite ({actual} < {expected} octets)")
            }
            RingError::OutOfBounds => write!(f, "bloc PCM hors limites du tampon circulaire"),
            RingError::NonFiniteSample => write!(f, "échantillon PCM NaN ou infini rejeté"),
            RingError::InvalidPts { pts_us } => write!(f, "horodatage PCM invalide ou non monotone ({pts_us} us)"),
        }
    }
}

impl std::error::Error for RingError {}

/// Côté fils audio : mappe en écriture la section anonyme créée et accordée par le principal.
pub struct PcmRingWriter {
    section: MappedSection,
}

impl PcmRingWriter {
    /// Ouvre en écriture la section détenue exclusivement par l'appelant.
    pub fn from_inherited(handle: OwnedSection, capacity_bytes: u32) -> Result<Self, RingError> {
        if capacity_bytes == 0 || capacity_bytes > MAX_AUDIO_RING_BYTES || !capacity_bytes.is_multiple_of(4) {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        Ok(Self { section: MappedSection::open_writable(handle, capacity_bytes)? })
    }

    /// Ouvre en écriture une section reçue du principal, dont la taille est celle de l'objet.
    #[cfg(target_os = "macos")]
    pub fn from_received(section: OwnedSection) -> Result<Self, RingError> {
        let len = section::size_of(&section).map_err(RingError::Io)?;
        Self::from_inherited(section, u32::try_from(len).map_err(|_| RingError::InvalidParam("capacity_bytes"))?)
    }

    /// Valeur à confirmer dans `AudioRingInit::handle` : la poignée héritée sous Windows, une constante sur macOS.
    pub fn raw_handle(&self) -> u64 {
        self.section.announced_handle()
    }

    /// Capacité en octets du tampon circulaire.
    pub fn capacity_bytes(&self) -> u32 {
        self.section.len as u32
    }

    /// Écrit un bloc d'échantillons `f32` petit-boutiens à `offset_bytes`.
    pub fn write_block(&mut self, offset_bytes: u32, samples: &[f32]) -> Result<(), RingError> {
        if !offset_bytes.is_multiple_of(4) {
            return Err(RingError::OutOfBounds);
        }
        let byte_len = samples.len().checked_mul(4).ok_or(RingError::OutOfBounds)?;
        let start = offset_bytes as usize;
        let end = start.checked_add(byte_len).ok_or(RingError::OutOfBounds)?;
        if end > self.section.len {
            return Err(RingError::OutOfBounds);
        }
        // SAFETY : `start..end` est dans `0..self.section.len` et la vue du fils est mappée en écriture.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.section.as_ptr().add(start), byte_len) };
        for (chunk, sample) in dst.as_chunks_mut::<4>().0.iter_mut().zip(samples.iter()) {
            *chunk = sample.to_le_bytes();
        }
        Ok(())
    }
}

/// Côté principal : crée la section anonyme, la mappe en lecture seule stricte et revalide chaque bloc PCM.
pub struct PcmRingReader {
    section: MappedSection,
    format: Option<PcmFormat>,
    last_pts_us: Option<i64>,
    /// Tampon privé de copie pour éviter tout TOCTOU lors de la validation des `f32`.
    scratch: Vec<u8>,
}

impl PcmRingReader {
    /// Crée côté principal une section anonyme et la mappe en lecture seule stricte.
    pub fn create(capacity_bytes: u32) -> Result<Self, RingError> {
        if capacity_bytes == 0 || capacity_bytes > MAX_AUDIO_RING_BYTES || !capacity_bytes.is_multiple_of(4) {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        let section = MappedSection::create(capacity_bytes)?;
        Ok(Self { section, format: None, last_pts_us: None, scratch: Vec::new() })
    }

    /// Section à passer à `Supervisor::spawn_with_section` (Windows) ou `Launcher::supervise_audio` (macOS).
    pub fn section_handle(&self) -> BorrowedSection<'_> {
        self.section.borrow()
    }

    /// Valide le message `AudioRingInit` reçu du fils : refuse toute poignée qui ne correspond pas à la
    /// section créée par le principal (`expected_handle`), ainsi que toute capacité ou format hors bornes.
    pub fn accept_init(&mut self, ring: &AudioRingInit, expected_handle: u64) -> Result<PcmFormat, RingError> {
        if ring.handle != expected_handle {
            return Err(RingError::UntrustedHandle);
        }
        if ring.capacity_bytes as usize != self.section.len {
            return Err(RingError::BackingTooSmall {
                expected: self.section.len,
                actual: ring.capacity_bytes as usize,
            });
        }
        let format = PcmFormat::new(ring.sample_rate, ring.channels).map_err(|e| match e {
            PcmError::InvalidSampleRate(_) => RingError::InvalidParam("sample_rate"),
            PcmError::InvalidChannels(_) => RingError::InvalidParam("channels"),
            _ => RingError::InvalidParam("format"),
        })?;
        self.format = Some(format);
        self.last_pts_us = None;
        Ok(format)
    }

    pub fn format(&self) -> Option<PcmFormat> {
        self.format
    }

    pub fn sample_rate(&self) -> u32 {
        self.format.map_or(0, PcmFormat::sample_rate)
    }

    pub fn channels(&self) -> u8 {
        self.format.map_or(0, PcmFormat::channels)
    }

    pub fn capacity_bytes(&self) -> u32 {
        self.section.len as u32
    }

    /// Réinitialise le suivi de monotonicité PTS après un `Seek`.
    pub fn reset_pts(&mut self) {
        self.last_pts_us = None;
    }

    /// Lit et revalide un bloc PCM depuis la mémoire partagée dans `out` et renvoie la vue validée
    /// ([`ValidatedPcmBlock`]) prête pour `PcmResampler` et `WasapiOutput`.
    ///
    /// En cas d'erreur (notamment `NaN` ou `Inf`), `out` est laissé vide et aucun échantillon invalide
    /// n'est propagé (CS2).
    pub fn read_validated_block<'a>(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &'a mut Vec<f32>,
    ) -> Result<ValidatedPcmBlock<'a>, RingError> {
        out.clear();
        let format = self.format.ok_or(RingError::InvalidParam("unconfigured"))?;
        if !offset_bytes.is_multiple_of(4) || frames == 0 || frames > MAX_AUDIO_BLOCK_FRAMES {
            return Err(RingError::OutOfBounds);
        }
        if !(-MAX_POSITION_US..=MAX_POSITION_US).contains(&pts_us) {
            return Err(RingError::InvalidPts { pts_us });
        }
        if let Some(prev) = self.last_pts_us
            && pts_us < prev
        {
            return Err(RingError::InvalidPts { pts_us });
        }

        let sample_count = usize::try_from(frames)
            .ok()
            .and_then(|f| f.checked_mul(usize::from(format.channels())))
            .ok_or(RingError::OutOfBounds)?;
        let byte_len = sample_count.checked_mul(4).ok_or(RingError::OutOfBounds)?;
        let start = offset_bytes as usize;
        let end = start.checked_add(byte_len).ok_or(RingError::OutOfBounds)?;
        if end > self.section.len {
            return Err(RingError::OutOfBounds);
        }

        // Copie unique dans un tampon privé avant validation (prévient tout TOCTOU avec le fils).
        self.scratch.resize(byte_len, 0);
        // SAFETY : `start..end` est borné dans `0..self.section.len` et la vue, créée par le principal, est lisible en
        // entier tant que `self.section` vit.
        unsafe {
            let src = self.section.as_ptr().add(start);
            std::ptr::copy_nonoverlapping(src, self.scratch.as_mut_ptr(), byte_len);
        }

        out.reserve(sample_count);
        for chunk in self.scratch.as_chunks::<4>().0 {
            out.push(f32::from_le_bytes(*chunk));
        }

        // Frontière PCM unique : rejette NaN / +Inf / -Inf et désalignement avant toute consommation.
        if let Err(err) = ValidatedPcmBlock::validate(format, out.as_slice()) {
            out.clear();
            return Err(match err {
                PcmError::NonFiniteSample => RingError::NonFiniteSample,
                _ => RingError::OutOfBounds,
            });
        }
        self.last_pts_us = Some(pts_us);
        ValidatedPcmBlock::validate(format, out.as_slice()).map_err(|_| RingError::OutOfBounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_non_accordee_par_le_principal_est_rejetee() {
        let mut reader = PcmRingReader::create(64 * 1024).expect("création section principale");
        let rogue = AudioRingInit {
            epoch: 1,
            handle: 0xDEAD,
            capacity_bytes: 64 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "rogue".to_string(),
        };
        assert!(matches!(reader.accept_init(&rogue, 0x1234), Err(RingError::UntrustedHandle)));
    }

    #[test]
    fn ecrivain_prend_owned_handle_exclusif_et_ecrit_bloc() {
        let mut reader = PcmRingReader::create(64 * 1024).expect("création section principale");
        let dup = reader.section_handle().try_clone_to_owned().expect("duplication OwnedHandle");
        let bad_dup = reader.section_handle().try_clone_to_owned().expect("duplication OwnedHandle");
        assert!(matches!(PcmRingWriter::from_inherited(bad_dup, 0), Err(RingError::InvalidParam("capacity_bytes"))));

        let mut writer = PcmRingWriter::from_inherited(dup, 64 * 1024).expect("ouverture écrivain OwnedHandle");
        let expected_handle = writer.raw_handle();
        let init = AudioRingInit {
            epoch: 1,
            handle: expected_handle,
            capacity_bytes: 64 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "test".to_string(),
        };
        reader.accept_init(&init, expected_handle).expect("accept_init");
        writer.write_block(0, &[0.25, -0.25, 0.5, -0.5]).expect("write_block");

        let mut out = Vec::new();
        reader.read_validated_block(0, 2, 0, &mut out).expect("read_validated_block");
        assert_eq!(out, vec![0.25, -0.25, 0.5, -0.5]);
    }

    #[test]
    fn given_a_non_finite_or_out_of_range_block_when_read_then_it_is_refused_and_nothing_is_kept() {
        let mut reader = PcmRingReader::create(64 * 1024).expect("création");
        let mut writer =
            PcmRingWriter::from_inherited(reader.section_handle().try_clone_to_owned().expect("copie"), 64 * 1024)
                .expect("écrivain");
        let handle = writer.raw_handle();
        let init = AudioRingInit {
            epoch: 1,
            handle,
            capacity_bytes: 64 * 1024,
            sample_rate: 48_000,
            channels: 2,
            decoder: "test".to_string(),
        };
        reader.accept_init(&init, handle).expect("accept_init");
        let mut out = vec![1.0];
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            writer.write_block(0, &[0.0, bad]).expect("write_block");
            assert!(matches!(reader.read_validated_block(0, 1, 0, &mut out), Err(RingError::NonFiniteSample)));
            assert!(out.is_empty());
        }
        assert!(matches!(reader.read_validated_block(64 * 1024 - 4, 1, 0, &mut out), Err(RingError::OutOfBounds)));
        assert!(matches!(writer.write_block(64 * 1024 - 4, &[0.0, 0.0]), Err(RingError::OutOfBounds)));
    }
}
