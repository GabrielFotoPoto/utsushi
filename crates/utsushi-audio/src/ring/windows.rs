//! Section du tampon PCM sous Windows : `CreateFileMappingW` avec `PAGE_READWRITE | SEC_COMMIT`, sans nom. Le principal
//! la mappe en `FILE_MAP_READ` uniquement, le fils en `FILE_MAP_WRITE`.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
pub(super) use std::os::windows::io::{BorrowedHandle as BorrowedSection, OwnedHandle as OwnedSection};

use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile,
    VirtualQuery,
};
use windows::core::PCWSTR;

use super::RingError;

/// Borne haute d'une poignée Windows transmise sur 32 bits.
const MAX_WIN_HANDLE: u64 = 0xFFFF_FFFE;

/// Vue mappée RAII (libère automatiquement `UnmapViewOfFile` puis `OwnedHandle` au `Drop`).
pub(super) struct MappedSection {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    pub(super) len: usize,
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

impl MappedSection {
    /// Côté principal : section neuve, entièrement engagée, mappée en lecture seule.
    pub(super) fn create(capacity_bytes: u32) -> Result<Self, RingError> {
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

        Ok(section)
    }

    /// Côté fils : mappe en écriture une section reçue.
    pub(super) fn open_writable(handle: OwnedHandle, capacity_bytes: u32) -> Result<Self, RingError> {
        let raw_handle = handle.as_raw_handle() as u64;
        if raw_handle == 0 || raw_handle > MAX_WIN_HANDLE {
            return Err(RingError::InvalidParam("handle"));
        }
        // SAFETY : `handle` est une poignée propriétaire (`OwnedHandle`) de section mappable en `FILE_MAP_WRITE`.
        let view =
            unsafe { MapViewOfFile(HANDLE(handle.as_raw_handle()), FILE_MAP_WRITE, 0, 0, capacity_bytes as usize) };
        if view.Value.is_null() {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        Ok(MappedSection { view, len: capacity_bytes as usize, handle })
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.view.Value.cast()
    }

    pub(super) fn borrow(&self) -> BorrowedSection<'_> {
        self.handle.as_handle()
    }

    pub(super) fn announced_handle(&self) -> u64 {
        self.handle.as_raw_handle() as u64
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Memory::PAGE_READONLY;

    use super::*;

    #[test]
    fn section_principale_est_engagee_et_en_lecture_seule() {
        let section = MappedSection::create(64 * 1024).expect("création section principale");
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY : adresse de vue valide appartenant à `section`.
        let queried = unsafe {
            VirtualQuery(Some(section.view.Value), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>())
        };
        assert!(queried > 0);
        assert_eq!(info.State, MEM_COMMIT, "la section principale doit être engagée (MEM_COMMIT)");
        assert_eq!(info.Protect, PAGE_READONLY, "la vue du principal doit être en lecture seule stricte");
    }
}
