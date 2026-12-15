//! Tampon circulaire PCM f32 anonyme en mémoire partagée Windows (lot son S.1).
//!
//! - Le fils crée une section anonyme (`CreateFileMappingW` avec nom nul, jamais d'objet nommé global).
//! - Le principal importe la poignée via `Child::import_handle` avec **`FILE_MAP_READ` uniquement**,
//!   vérifie la taille réelle de la vue mappée (`VirtualQuery`, C16) et recopie chaque bloc dans un tampon
//!   privé avant de vérifier que chaque échantillon est fini (`is_finite()`, rejet de tout `NaN`/`Inf`).
#![allow(unsafe_code)]

use std::fmt;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use utsushi_ipc::AudioRingInit;
use utsushi_ipc::limits::{
    MAX_AUDIO_BLOCK_FRAMES, MAX_AUDIO_CHANNELS, MAX_AUDIO_RING_BYTES, MAX_AUDIO_SAMPLE_RATE, MAX_POSITION_US,
    MIN_AUDIO_SAMPLE_RATE,
};
use utsushi_process::Child;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile, VirtualQuery,
};
use windows::core::PCWSTR;

/// Erreur de création, d'import ou de lecture d'un tampon circulaire PCM.
#[derive(Debug)]
pub enum RingError {
    /// Paramètre hors bornes du contrat IPC v4.
    InvalidParam(&'static str),
    /// Erreur système lors de la création, de l'import ou du mappage de la section.
    Io(io::Error),
    /// La section importée est plus petite que la capacité annoncée par le fils (C16).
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
    _handle: OwnedHandle,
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

/// Côté fils audio : crée la section anonyme en lecture/écriture et y écrit les blocs PCM f32.
pub struct PcmRingWriter {
    section: MappedSection,
    raw_handle: u64,
}

impl PcmRingWriter {
    /// Crée un tampon circulaire PCM anonyme de `capacity_bytes` octets (`4..=MAX_AUDIO_RING_BYTES`, multiple de 4).
    pub fn create(capacity_bytes: u32) -> Result<Self, RingError> {
        if capacity_bytes == 0 || capacity_bytes > MAX_AUDIO_RING_BYTES || !capacity_bytes.is_multiple_of(4) {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        // SAFETY : création d'une section anonyme (nom nul, pas d'objet nommé global) adossée au fichier d'échange.
        let handle = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, capacity_bytes, PCWSTR::null())
        }
        .map_err(|e| RingError::Io(io::Error::from_raw_os_error(e.code().0)))?;
        // SAFETY : `handle` vient d'être créé avec succès et nous en sommes l'unique propriétaire.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let raw_handle = owned.as_raw_handle() as u64;

        // SAFETY : mappage de `capacity_bytes` octets en écriture depuis la section fraîchement créée.
        let view =
            unsafe { MapViewOfFile(HANDLE(owned.as_raw_handle()), FILE_MAP_WRITE, 0, 0, capacity_bytes as usize) };
        if view.Value.is_null() {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        Ok(Self { section: MappedSection { view, len: capacity_bytes as usize, _handle: owned }, raw_handle })
    }

    /// Valeur numérique de la poignée locale à annoncer dans `AudioRingInit::handle`.
    pub fn raw_handle(&self) -> u64 {
        self.raw_handle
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
}

/// Côté principal : importe la section en lecture seule stricte et revalide chaque bloc PCM.
pub struct PcmRingReader {
    section: MappedSection,
    sample_rate: u32,
    channels: u8,
    last_pts_us: Option<i64>,
    /// Tampon privé de copie pour éviter tout TOCTOU lors de la validation des `f32`.
    scratch: Vec<u8>,
}

impl PcmRingReader {
    /// Importe la section annoncée par `AudioRingInit` depuis `child` avec **`FILE_MAP_READ` uniquement**.
    pub fn from_child(child: &Child, ring: &AudioRingInit) -> Result<Self, RingError> {
        if ring.capacity_bytes == 0
            || ring.capacity_bytes > MAX_AUDIO_RING_BYTES
            || !ring.capacity_bytes.is_multiple_of(4)
        {
            return Err(RingError::InvalidParam("capacity_bytes"));
        }
        if !(MIN_AUDIO_SAMPLE_RATE..=MAX_AUDIO_SAMPLE_RATE).contains(&ring.sample_rate) {
            return Err(RingError::InvalidParam("sample_rate"));
        }
        if !(1..=MAX_AUDIO_CHANNELS).contains(&ring.channels) {
            return Err(RingError::InvalidParam("channels"));
        }
        // Importation avec droit lecture seule uniquement (jamais FILE_MAP_WRITE côté principal).
        let owned = child.import_handle(ring.handle, FILE_MAP_READ.0).map_err(RingError::Io)?;
        let expected = ring.capacity_bytes as usize;

        // SAFETY : `owned` est une poignée valide dans notre processus avec `FILE_MAP_READ` ;
        // `MapViewOfFile` échoue si la poignée n'est pas une section ou si la section est trop petite.
        let view = unsafe { MapViewOfFile(HANDLE(owned.as_raw_handle()), FILE_MAP_READ, 0, 0, expected) };
        if view.Value.is_null() {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        let section = MappedSection { view, len: expected, _handle: owned };

        // Vérifie la taille effective de la région mappée (C16).
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY : `section.view.Value` est une adresse valide de vue mappée.
        let queried = unsafe {
            VirtualQuery(Some(section.view.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if queried == 0 {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        if info.RegionSize < expected {
            return Err(RingError::BackingTooSmall { expected, actual: info.RegionSize });
        }

        Ok(Self {
            section,
            sample_rate: ring.sample_rate,
            channels: ring.channels,
            last_pts_us: None,
            scratch: Vec::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    pub fn capacity_bytes(&self) -> u32 {
        self.section.len as u32
    }

    /// Réinitialise le suivi de monotonicité PTS après un `Seek`.
    pub fn reset_pts(&mut self) {
        self.last_pts_us = None;
    }

    /// Lit et revalide un bloc PCM depuis la mémoire partagée dans `out`.
    ///
    /// En cas d'erreur (notamment `NaN` ou `Inf`), `out` est laissé vide et aucun échantillon invalide
    /// n'est propagé (CS2).
    pub fn read_validated_block(
        &mut self,
        offset_bytes: u32,
        frames: u32,
        pts_us: i64,
        out: &mut Vec<f32>,
    ) -> Result<(), RingError> {
        out.clear();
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
            .and_then(|f| f.checked_mul(usize::from(self.channels)))
            .ok_or(RingError::OutOfBounds)?;
        let byte_len = sample_count.checked_mul(4).ok_or(RingError::OutOfBounds)?;
        let start = offset_bytes as usize;
        let end = start.checked_add(byte_len).ok_or(RingError::OutOfBounds)?;
        if end > self.section.len {
            return Err(RingError::OutOfBounds);
        }

        // Copie unique dans un tampon privé avant validation (prévient tout TOCTOU avec le fils).
        self.scratch.resize(byte_len, 0);
        // SAFETY : `start..end` est borné dans `0..self.section.len` et la vue est mappée en `FILE_MAP_READ`.
        unsafe {
            let src = self.section.view.Value.cast::<u8>().add(start);
            std::ptr::copy_nonoverlapping(src, self.scratch.as_mut_ptr(), byte_len);
        }

        // Validation stricte avant de toucher `out` : rejette tout NaN / +Inf / -Inf (CS2).
        for chunk in self.scratch.as_chunks::<4>().0 {
            let sample = f32::from_le_bytes(*chunk);
            if !sample.is_finite() {
                return Err(RingError::NonFiniteSample);
            }
        }

        out.reserve(sample_count);
        for chunk in self.scratch.as_chunks::<4>().0 {
            out.push(f32::from_le_bytes(*chunk));
        }
        self.last_pts_us = Some(pts_us);
        Ok(())
    }
}
