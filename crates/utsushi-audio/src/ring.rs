//! Tampon circulaire PCM f32 anonyme en mémoire partagée Windows (lot son S.1).
//!
//! - Le **principal** crée la section anonyme engagée (`CreateFileMappingW` avec `PAGE_READWRITE | SEC_COMMIT`,
//!   nom nul, jamais d'objet nommé global) et la mappe en **`FILE_MAP_READ` uniquement**.
//! - Le principal transmet au fils une poignée dupliquée avec le seul droit minimal `FILE_MAP_WRITE` via
//!   `Supervisor::spawn_with_section` (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`).
//! - Le principal n'importe jamais une section choisie par le fils : `accept_init` exige la poignée exacte
//!   qu'il a lui-même accordée, et `read_validated_block` recopie chaque bloc dans un tampon privé avant
//!   de vérifier que chaque échantillon est fini (`is_finite()`, rejet de tout `NaN`/`Inf`).
#![allow(unsafe_code)]

use std::fmt;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use utsushi_ipc::AudioRingInit;
use utsushi_ipc::limits::{MAX_AUDIO_BLOCK_FRAMES, MAX_AUDIO_RING_BYTES, MAX_POSITION_US};

use crate::pcm::{PcmError, PcmFormat, ValidatedPcmBlock};
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile,
    VirtualQuery,
};
use windows::core::PCWSTR;

/// Borne haute d'une poignée Windows transmise sur 32 bits.
const MAX_WIN_HANDLE: u64 = 0xFFFF_FFFE;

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

/// Vue mappée RAII (libère automatiquement `UnmapViewOfFile` puis `OwnedHandle` au `Drop`).
struct MappedSection {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    handle: OwnedHandle,
}

// SAFETY : la vue est détenue exclusivement par son propriétaire (`PcmRingWriter` ou `PcmRingReader`).
unsafe impl Send for MappedSection {}

impl Drop for MappedSection {
    fn drop(&mut self) {
        // SAFETY : `self.view` provient d'un `MapViewOfFile` réussi et n'est démappé qu'ici.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}

/// Côté fils audio : mappe en écriture la section anonyme créée et accordée par le principal.
pub struct PcmRingWriter {
    section: MappedSection,
}

impl PcmRingWriter {
    /// Ouvre en écriture (`FILE_MAP_WRITE`) la poignée de section détenue exclusivement par l'appelant.
    pub fn from_inherited(handle: OwnedHandle, capacity_bytes: u32) -> Result<Self, RingError> {
        let raw_handle = handle.as_raw_handle() as u64;
        if raw_handle == 0 || raw_handle > MAX_WIN_HANDLE {
            return Err(RingError::InvalidParam("handle"));
        }
        if capacity_bytes == 0 || capacity_bytes > MAX_AUDIO_RING_BYTES || !capacity_bytes.is_multiple_of(4) {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        // SAFETY : `handle` est une poignée propriétaire (`OwnedHandle`) de section mappable en `FILE_MAP_WRITE`.
        let view =
            unsafe { MapViewOfFile(HANDLE(handle.as_raw_handle()), FILE_MAP_WRITE, 0, 0, capacity_bytes as usize) };
        if view.Value.is_null() {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        Ok(Self { section: MappedSection { view, len: capacity_bytes as usize, handle } })
    }

    /// Valeur numérique de la poignée héritée à confirmer dans `AudioRingInit::handle`.
    pub fn raw_handle(&self) -> u64 {
        self.section.handle.as_raw_handle() as u64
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
        // SAFETY : `start..end` est dans `0..self.section.len` et la vue est mappée en `FILE_MAP_WRITE`.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.section.view.Value.cast::<u8>().add(start), byte_len) };
        for (chunk, sample) in dst.as_chunks_mut::<4>().0.iter_mut().zip(samples.iter()) {
            *chunk = sample.to_le_bytes();
        }
        Ok(())
    }

    /// Diagnostic temporaire pour la CI : ecrit une chaine UTF-8 en debut de section.
    pub fn write_diag(&mut self, msg: &str) {
        let bytes = msg.as_bytes();
        let max_payload = self.section.len.saturating_sub(4).min(4096);
        let n = bytes.len().min(max_payload);
        // SAFETY : `4 + n <= self.section.len` et la vue est mappee en `FILE_MAP_WRITE`.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.section.view.Value.cast::<u8>(), 4 + n) };
        dst[..4].copy_from_slice(&(n as u32).to_le_bytes());
        dst[4..4 + n].copy_from_slice(&bytes[..n]);
    }
}

/// Côté principal : crée la section anonyme engagée (`SEC_COMMIT`), la mappe en lecture seule stricte
/// (`FILE_MAP_READ`) et revalide chaque bloc PCM.
pub struct PcmRingReader {
    section: MappedSection,
    format: Option<PcmFormat>,
    last_pts_us: Option<i64>,
    /// Tampon privé de copie pour éviter tout TOCTOU lors de la validation des `f32`.
    scratch: Vec<u8>,
}

impl PcmRingReader {
    /// Crée côté principal une section anonyme entièrement engagée (`PAGE_READWRITE | SEC_COMMIT`)
    /// et la mappe en lecture seule stricte (`FILE_MAP_READ`).
    pub fn create(capacity_bytes: u32) -> Result<Self, RingError> {
        if capacity_bytes == 0 || capacity_bytes > MAX_AUDIO_RING_BYTES || !capacity_bytes.is_multiple_of(4) {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        let expected = capacity_bytes as usize;
        // SAFETY : création d'une section anonyme (nom nul) adossée au fichier d'échange avec `SEC_COMMIT`
        // pour garantir que toutes les pages sont engagées dès la création (aucun défaut de page possible).
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_PROTECTION_FLAGS(PAGE_READWRITE.0 | SEC_COMMIT.0),
                0,
                capacity_bytes,
                PCWSTR::null(),
            )
        }
        .map_err(|e| RingError::Io(io::Error::from_raw_os_error(e.code().0)))?;
        // SAFETY : `handle` vient d'être créé par le principal et lui appartient exclusivement.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };

        // SAFETY : mappage en lecture seule stricte côté principal (jamais FILE_MAP_WRITE).
        let view = unsafe { MapViewOfFile(HANDLE(owned.as_raw_handle()), FILE_MAP_READ, 0, 0, expected) };
        if view.Value.is_null() {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        let section = MappedSection { view, len: expected, handle: owned };

        // Vérifie que la région mappée est bien engagée (`MEM_COMMIT`) et couvre toute la capacité (C16).
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY : `section.view.Value` est une adresse valide de vue mappée.
        let queried = unsafe {
            VirtualQuery(Some(section.view.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if queried == 0 {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        if info.State != MEM_COMMIT || info.RegionSize < expected {
            return Err(RingError::BackingTooSmall { expected, actual: info.RegionSize });
        }

        Ok(Self { section, format: None, last_pts_us: None, scratch: Vec::new() })
    }

    /// Poignée de la section à passer à `Supervisor::spawn_with_section` (dupliquée en `FILE_MAP_WRITE` uniquement).
    pub fn section_handle(&self) -> BorrowedHandle<'_> {
        self.section.handle.as_handle()
    }

    /// Diagnostic temporaire pour la CI : relit la chaine ecrite par `PcmRingWriter::write_diag`.
    pub fn read_diag(&self) -> String {
        if self.section.len < 4 {
            return String::new();
        }
        // SAFETY : lecture seule sur la section mappee `FILE_MAP_READ`.
        let src = unsafe { std::slice::from_raw_parts(self.section.view.Value.cast::<u8>(), self.section.len) };
        let len = u32::from_le_bytes([src[0], src[1], src[2], src[3]]) as usize;
        let n = len.min(self.section.len - 4).min(4096);
        String::from_utf8_lossy(&src[4..4 + n]).into_owned()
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
        // SAFETY : `start..end` est borné dans `0..self.section.len` et la vue est mappée en `FILE_MAP_READ`
        // sur une section `SEC_COMMIT` créée par le principal.
        unsafe {
            let src = self.section.view.Value.cast::<u8>().add(start);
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
    use windows::Win32::System::Memory::PAGE_READONLY;

    #[test]
    fn section_principale_est_engagee_lecture_seule_et_rejette_poignee_etrangere() {
        let mut reader = PcmRingReader::create(64 * 1024).expect("création section principale");
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY : adresse de vue valide appartenant à `reader`.
        let queried = unsafe {
            VirtualQuery(Some(reader.section.view.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
        };
        assert!(queried > 0);
        assert_eq!(info.State, MEM_COMMIT, "la section principale doit être engagée (MEM_COMMIT)");
        assert_eq!(info.Protect, PAGE_READONLY, "la vue du principal doit être en lecture seule stricte");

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
}
