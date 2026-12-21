//! Côté fils : se confiner avant toute donnée, puis recevoir le fichier ou la liaison des paquets.
//!
//! Un fils commence par [`confine`], qui pour le décodage ouvre aussi le canal des images. Il n'obtient le canal du fichier ([`FileChannel`]) qu'une fois confiné, et ne
//! peut y prendre qu'un seul fichier. Le principal ne le croit pas sur parole : il vérifie auprès du système.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};

use super::images::PendingChannel;
use super::packets::PacketEnd;
use super::profile::{self, ChildRole};
use super::{CONTROL_FD, os};

pub use super::images::ImageSender;

/// Code de sortie d'un fils que le système a refusé de confiner (le même que sous Windows, `child_main.rs`).
pub const EXIT_NOT_CONFINED: u8 = 4;

/// Valeur de `file_handle` dans les messages d'ouverture sur macOS : le fichier n'est pas désigné par une valeur, il
/// arrive par le canal ([`FileChannel::take_file`]). Le contrat IPC refuse 0.
pub const FILE_FROM_CHANNEL: u64 = 1;

/// Valeur de `handle` dans `AudioRingInit` sur macOS : le tampon PCM vient du principal par le canal
/// ([`FileChannel::take_ring`]), le fils n'en désigne aucun.
pub const RING_FROM_CHANNEL: u64 = 1;

/// Annonce du fils, une fois confiné.
pub(super) const READY: &[u8; 16] = b"UTSUSHI-READY-1\n";
/// Message du principal qui porte le descripteur du fichier.
pub(super) const FILE: &[u8; 16] = b"UTSUSHI-FILE--1\n";
/// Message du principal qui porte le tampon PCM du fils audio.
pub(super) const RING: &[u8; 16] = b"UTSUSHI-RING--1\n";

/// Le confinement, ou le canal des images qui le précède, n'a pas pu être mis en place : le fils doit s'arrêter avec [`EXIT_NOT_CONFINED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotConfined;

/// Applique le profil de `role` au processus courant, sans retour possible, puis s'annonce au principal. À appeler en
/// première instruction de `main`.
pub fn confine(role: ChildRole) -> Result<FileChannel, NotConfined> {
    let exe = std::env::current_exe().map_err(|_| NotConfined)?;
    let dir = profile::real_exe_dir(&exe).ok_or(NotConfined)?;
    confine_with(Some(&profile::profile(role, &dir)), role == ChildRole::Decode)
}

/// Fautes d'essai (CM6, CM26) : profil quelconque, ou aucun confinement avec `None`, mais la même annonce.
#[cfg(all(feature = "test-faults", debug_assertions))]
pub fn confine_with_fault(profile: Option<&str>) -> Result<FileChannel, NotConfined> {
    confine_with(profile, false)
}

/// Texte du profil d'un rôle, pour en dériver des variantes fautives.
#[cfg(all(feature = "test-faults", debug_assertions))]
pub fn profile_text(role: ChildRole) -> String {
    let exe = std::env::current_exe().expect("exécutable courant");
    profile::profile(role, &profile::real_exe_dir(&exe).expect("dossier de l'exécutable"))
}

fn confine_with(profile: Option<&str>, with_images: bool) -> Result<FileChannel, NotConfined> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::SeqCst) {
        return Err(NotConfined);
    }
    // SAFETY : descripteur hérité à la création, pris une seule fois (`TAKEN`).
    let control = unsafe { OwnedFd::from_raw_fd(CONTROL_FD) };
    if !matches!(os::file_kind(control.as_fd()), Ok(libc::S_IFSOCK)) {
        // Lancé à la main : le descripteur 3, s'il existe, n'est pas à nous.
        std::mem::forget(control);
        return Err(NotConfined);
    }
    // Le profil interdit ensuite de chercher ce rendez-vous. Rien ne vient encore du média.
    let pending = with_images.then(|| PendingChannel::meet(control.as_fd())).transpose().map_err(|_| NotConfined)?;
    if profile.is_some_and(|profile| !profile::enter(profile)) {
        return Err(NotConfined);
    }
    os::send(control.as_fd(), READY, &[]).map_err(|_| NotConfined)?;
    let images = pending.map(PendingChannel::open).transpose().map_err(|_| NotConfined)?;
    Ok(FileChannel { control, images })
}

/// Canal par lequel arrive le fichier, une seule fois : [`FileChannel::take_file`] le consomme et le ferme.
#[derive(Debug)]
pub struct FileChannel {
    control: OwnedFd,
    images: Option<ImageSender>,
}

impl FileChannel {
    /// Le canal des images, pour le fils de décodage seulement ; une seule fois.
    pub fn take_images(&mut self) -> Option<ImageSender> {
        self.images.take()
    }

    /// Attend la liaison des paquets : lecture, puis écriture.
    pub fn take_packets(&self) -> io::Result<(File, File)> {
        PacketEnd::take(&self.control)
    }

    /// Attend la mémoire partagée où le fils audio écrit son PCM ; elle précède le fichier.
    pub fn take_ring(&self) -> io::Result<OwnedFd> {
        let mut message = [0; RING.len()];
        let mut fds = os::receive_exact(self.control.as_fd(), &mut message, 1, None)?;
        match fds.pop() {
            Some(fd) if &message == RING => Ok(fd),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    /// Le fichier annoncé par un message d'ouverture. Une autre valeur que [`FILE_FROM_CHANNEL`] est refusée sans
    /// attendre : aucun fichier ne viendrait.
    pub fn take_announced_file(self, file_handle: u64) -> io::Result<File> {
        if file_handle != FILE_FROM_CHANNEL {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.take_file()
    }

    /// Attend le fichier du principal. Refuse tout ce qui n'est pas un fichier ordinaire ouvert en lecture seule.
    pub fn take_file(self) -> io::Result<File> {
        let mut message = [0; FILE.len()];
        let mut fds = os::receive_exact(self.control.as_fd(), &mut message, 1, None)?;
        match fds.pop() {
            Some(fd) if &message == FILE && os::is_read_only_file(fd.as_fd())? => Ok(File::from(fd)),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}
