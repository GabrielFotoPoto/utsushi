//! Section du tampon PCM sur macOS : objet `shm_open` au nom aléatoire, retiré de l'espace de noms dès sa création. Le
//! principal la mappe en lecture seule, le fils en écriture.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
pub(super) use std::os::fd::{BorrowedFd as BorrowedSection, OwnedFd as OwnedSection};
use std::ptr::NonNull;

use utsushi_process::child_side::RING_FROM_CHANNEL;

use super::RingError;

/// Vue mappée, libérée avec son descripteur.
pub(super) struct MappedSection {
    view: NonNull<u8>,
    pub(super) len: usize,
    fd: OwnedFd,
}

// SAFETY : la vue est détenue exclusivement par son propriétaire (`PcmRingWriter` ou `PcmRingReader`).
unsafe impl Send for MappedSection {}

impl Drop for MappedSection {
    fn drop(&mut self) {
        // SAFETY : la vue vient d'un `mmap` réussi de cette longueur et n'est libérée qu'ici.
        unsafe {
            libc::munmap(self.view.as_ptr().cast(), self.len);
        }
    }
}

impl MappedSection {
    /// Côté principal : section neuve, mappée en lecture seule. Le noyau ne laisse fixer la taille d'un tel objet
    /// qu'une fois : le fils ne peut pas la réduire sous la vue du principal.
    pub(super) fn create(capacity_bytes: u32) -> Result<Self, RingError> {
        // SAFETY : sans argument ; tire un nombre du générateur du système.
        let tag = unsafe { (libc::arc4random(), libc::arc4random()) };
        let name = CString::new(format!("/utsushi-{:08x}{:08x}", tag.0, tag.1)).expect("nom sans octet nul");
        // SAFETY : nom C valide ; le descripteur rendu n'appartient qu'à nous ; le nom disparaît aussitôt.
        let fd = unsafe {
            let fd = libc::shm_open(name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
            if fd < 0 {
                return Err(RingError::Io(io::Error::last_os_error()));
            }
            libc::shm_unlink(name.as_ptr());
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY : descripteur valide.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), libc::off_t::from(capacity_bytes)) } != 0 {
            return Err(RingError::Io(io::Error::last_os_error()));
        }
        Self::map(fd, capacity_bytes, libc::PROT_READ)
    }

    /// Côté fils : mappe en écriture une section reçue.
    pub(super) fn open_writable(fd: OwnedFd, capacity_bytes: u32) -> Result<Self, RingError> {
        Self::map(fd, capacity_bytes, libc::PROT_READ | libc::PROT_WRITE)
    }

    fn map(fd: OwnedFd, capacity_bytes: u32, protection: libc::c_int) -> Result<Self, RingError> {
        let expected = capacity_bytes as usize;
        // Une vue plus grande que l'objet ferait tomber le processus au premier accès au-delà.
        let actual = usize::try_from(size_of(&fd).map_err(RingError::Io)?).unwrap_or(0);
        if actual < expected {
            return Err(RingError::BackingTooSmall { expected, actual });
        }
        // SAFETY : descripteur valide, longueur vérifiée ; la vue est libérée par `Drop`.
        let view =
            unsafe { libc::mmap(std::ptr::null_mut(), expected, protection, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        match NonNull::new(view.cast::<u8>()) {
            Some(view) if view.as_ptr().cast() != libc::MAP_FAILED => Ok(Self { view, len: expected, fd }),
            _ => Err(RingError::Io(io::Error::last_os_error())),
        }
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.view.as_ptr()
    }

    pub(super) fn borrow(&self) -> BorrowedSection<'_> {
        self.fd.as_fd()
    }

    pub(super) fn announced_handle(&self) -> u64 {
        RING_FROM_CHANNEL
    }
}

/// Taille d'une section reçue du principal.
pub(super) fn size_of(fd: &OwnedFd) -> io::Result<u64> {
    // SAFETY : structure remplie par `fstat` en cas de succès.
    let status = unsafe {
        let mut status = std::mem::zeroed::<libc::stat>();
        if libc::fstat(fd.as_raw_fd(), &mut status) != 0 {
            return Err(io::Error::last_os_error());
        }
        status
    };
    u64::try_from(status.st_size).map_err(|_| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_cannot_shrink_the_section_under_the_view_of_the_principal() {
        let section = MappedSection::create(64 * 1024).unwrap();
        let theirs = section.fd.try_clone().unwrap();
        for len in [0, 4096, 1 << 20] {
            // SAFETY : descripteur valide.
            assert_ne!(unsafe { libc::ftruncate(theirs.as_raw_fd(), len) }, 0, "{len}");
        }
        assert_eq!(size_of(&theirs).unwrap(), 64 * 1024);
    }

    #[test]
    fn a_section_smaller_than_announced_is_refused() {
        let section = MappedSection::create(16 * 1024).unwrap();
        let theirs = section.fd.try_clone().unwrap();
        assert!(matches!(MappedSection::open_writable(theirs, 64 * 1024), Err(RingError::BackingTooSmall { .. })));
    }
}
