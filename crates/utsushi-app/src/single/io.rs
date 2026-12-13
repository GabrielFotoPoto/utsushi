//! Entrées-sorties à échéance sur un tube : toute lecture, écriture ou attente de connexion est annulée à l'échéance
//! ou à la demande d'arrêt. Rien ne bloque sans limite (C53, C54).
#![allow(unsafe_code)]

use std::io;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

/// Nom de tube prêt pour Win32 : UTF-16 **terminé par un zéro et sans zéro intérieur**. Le type est la seule façon de
/// passer un nom à `CreateNamedPipeW`, `CreateFileW` ou `WaitNamedPipeW` : une fonction sûre ne peut donc jamais donner à
/// Windows un tampon sans terminaison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeName(Vec<u16>);

impl PipeName {
    pub fn new(name: &str) -> io::Result<PipeName> {
        if name.is_empty() || name.contains('\0') {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "nom de tube vide ou contenant un zéro"));
        }
        Ok(PipeName(name.encode_utf16().chain([0]).collect()))
    }

    pub fn as_wide_with_nul(&self) -> &[u16] {
        &self.0
    }

    pub fn as_pcwstr(&self) -> PCWSTR {
        PCWSTR(self.0.as_ptr())
    }
}

/// Un handle fermé à la destruction (tube, événement).
#[derive(Debug)]
pub struct Handle(pub HANDLE);

// SAFETY : un handle noyau est utilisable depuis n'importe quel fil ; la fermeture est unique (Drop).
unsafe impl Send for Handle {}
// SAFETY : seules des fonctions système thread-safe sont appelées sur `&Handle` (attente, signalisation).
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY : handle valide possédé.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Handle {
    /// Événement à réinitialisation manuelle, non signalé.
    pub fn event() -> io::Result<Handle> {
        // SAFETY : aucun pointeur de notre côté ; événement anonyme.
        unsafe { CreateEventW(None, true, false, None) }.map(Handle).map_err(io::Error::from)
    }

    pub fn signal(&self) {
        // SAFETY : événement valide.
        let _ = unsafe { SetEvent(self.0) };
    }
}

/// Pourquoi une opération n'a pas abouti.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fail {
    /// L'échéance est passée : l'opération est annulée.
    Timeout,
    /// L'arrêt a été demandé : l'opération est annulée.
    Stopped,
    /// Le système a refusé (`ERROR_MORE_DATA` : message plus grand que le tampon ; `ERROR_BROKEN_PIPE` : l'autre bout a fermé).
    Os(WIN32_ERROR),
}

pub fn os_error(error: &windows::core::Error) -> WIN32_ERROR {
    WIN32_ERROR(u32::try_from(error.code().0 & 0xFFFF).unwrap_or(0))
}

/// Délai restant avant `deadline`, en millisecondes (au moins 1 tant que l'échéance n'est pas passée, 0 sinon).
pub fn remaining_ms(deadline: Instant) -> u32 {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() { 0 } else { u32::try_from(left.as_millis().max(1)).unwrap_or(u32::MAX) }
}

/// Attend la fin d'une opération déjà lancée en mode recouvrant. À l'échéance ou à l'arrêt, l'opération est annulée
/// et attendue jusqu'à son terme : `overlapped` ne doit plus servir au système quand cette fonction rend la main.
pub fn finish(
    file: HANDLE,
    overlapped: &mut OVERLAPPED,
    done: &Handle,
    stop: Option<&Handle>,
    wait_ms: u32,
) -> Result<u32, Fail> {
    let handles: Vec<HANDLE> = std::iter::once(done.0).chain(stop.map(|h| h.0)).collect();
    // SAFETY : événements valides pendant l'appel.
    let woke = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
    let outcome = if woke == WAIT_OBJECT_0 {
        None
    } else if stop.is_some() && woke.0 == WAIT_OBJECT_0.0 + 1 {
        Some(Fail::Stopped)
    } else {
        Some(Fail::Timeout)
    };
    if let Some(reason) = outcome {
        let mut transferred = 0u32;
        // SAFETY : annule l'opération portée par cet `OVERLAPPED`, puis attend qu'elle soit terminée.
        let late = unsafe {
            let _ = CancelIoEx(file, Some(std::ptr::from_ref(overlapped)));
            GetOverlappedResult(file, overlapped, &mut transferred, true)
        };
        return settle(reason, late.map(|()| transferred).map_err(|error| os_error(&error)));
    }
    let mut transferred = 0u32;
    // SAFETY : l'opération est terminée (événement signalé).
    match unsafe { GetOverlappedResult(file, overlapped, &mut transferred, false) } {
        Ok(()) => Ok(transferred),
        Err(error) if os_error(&error) == ERROR_OPERATION_ABORTED => Err(Fail::Stopped),
        Err(error) => Err(Fail::Os(os_error(&error))),
    }
}

/// Le sort d'une opération annulée à l'échéance, d'après son **résultat final** (`GetOverlappedResult` après
/// `CancelIoEx`) : elle a pu aboutir avant que l'annulation ne l'atteigne, et ce qui a eu lieu a eu lieu (un envoi
/// abouti n'est pas un échec). Seule une annulation réelle (`ERROR_OPERATION_ABORTED`) garde la raison de l'échéance.
fn settle(reason: Fail, late: Result<u32, WIN32_ERROR>) -> Result<u32, Fail> {
    match late {
        Ok(transferred) => Ok(transferred),
        Err(code) if code == ERROR_OPERATION_ABORTED => Err(reason),
        Err(code) => Err(Fail::Os(code)),
    }
}

fn overlapped_with(event: &Handle) -> OVERLAPPED {
    OVERLAPPED { hEvent: event.0, ..OVERLAPPED::default() }
}

/// Lit un message (ou, en mode octets, ce qui est disponible) avant `deadline`.
pub fn read(file: &Handle, buffer: &mut [u8], stop: Option<&Handle>, deadline: Instant) -> Result<usize, Fail> {
    let event = Handle::event().map_err(|_| Fail::Os(WIN32_ERROR(0)))?;
    let mut overlapped = overlapped_with(&event);
    let mut immediate = 0u32;
    // SAFETY : `buffer` et `overlapped` vivent jusqu'à la fin de l'opération (`finish` l'attend ou l'annule).
    let started = unsafe { ReadFile(file.0, Some(buffer), Some(&mut immediate), Some(&mut overlapped)) };
    match started {
        Ok(()) => {}
        Err(error) if os_error(&error) == ERROR_IO_PENDING => {}
        Err(error) => return Err(Fail::Os(os_error(&error))),
    }
    finish(file.0, &mut overlapped, &event, stop, remaining_ms(deadline)).map(|n| n as usize)
}

/// Écrit `bytes` avant `deadline`.
pub fn write(file: &Handle, bytes: &[u8], stop: Option<&Handle>, deadline: Instant) -> Result<(), Fail> {
    let event = Handle::event().map_err(|_| Fail::Os(WIN32_ERROR(0)))?;
    let mut overlapped = overlapped_with(&event);
    let mut immediate = 0u32;
    // SAFETY : comme pour `read`.
    let started = unsafe { WriteFile(file.0, Some(bytes), Some(&mut immediate), Some(&mut overlapped)) };
    match started {
        Ok(()) => {}
        Err(error) if os_error(&error) == ERROR_IO_PENDING => {}
        Err(error) => return Err(Fail::Os(os_error(&error))),
    }
    let written = finish(file.0, &mut overlapped, &event, stop, remaining_ms(deadline))?;
    if written as usize == bytes.len() { Ok(()) } else { Err(Fail::Os(WIN32_ERROR(0))) }
}

/// Attend une connexion sur un tube serveur, sans limite de durée mais interruptible par `stop`.
pub fn accept(pipe: &Handle, stop: &Handle) -> Result<(), Fail> {
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    use windows::Win32::System::Pipes::ConnectNamedPipe;

    let event = Handle::event().map_err(|_| Fail::Os(WIN32_ERROR(0)))?;
    let mut overlapped = overlapped_with(&event);
    // SAFETY : `overlapped` vit jusqu'à la fin de l'opération.
    match unsafe { ConnectNamedPipe(pipe.0, Some(&mut overlapped)) } {
        Ok(()) => Ok(()),
        Err(error) if os_error(&error) == ERROR_PIPE_CONNECTED => Ok(()),
        Err(error) if os_error(&error) == ERROR_IO_PENDING => {
            finish(pipe.0, &mut overlapped, &event, Some(stop), INFINITE).map(|_| ())
        }
        Err(error) => Err(Fail::Os(os_error(&error))),
    }
}

/// Échéance à `after` d'aujourd'hui.
pub fn deadline_in(after: Duration) -> Instant {
    Instant::now() + after
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_operation_that_completed_while_being_cancelled_when_settled_then_its_result_counts() {
        // Revue T2 : un envoi qui aboutit pendant l'annulation à l'échéance a bien eu lieu ; le client ne doit pas le
        // prendre pour un échec et ouvrir seul le fichier que l'instance a reçu.
        assert_eq!(settle(Fail::Timeout, Ok(10)), Ok(10));
        assert_eq!(settle(Fail::Stopped, Ok(1)), Ok(1));
    }

    #[test]
    fn given_an_operation_really_cancelled_when_settled_then_the_reason_stays_a_certain_failure() {
        assert_eq!(settle(Fail::Timeout, Err(ERROR_OPERATION_ABORTED)), Err(Fail::Timeout));
        assert_eq!(settle(Fail::Stopped, Err(ERROR_OPERATION_ABORTED)), Err(Fail::Stopped));
    }

    #[test]
    fn given_an_operation_that_failed_for_another_reason_when_settled_then_the_system_error_is_kept() {
        let broken = WIN32_ERROR(109);
        assert_eq!(settle(Fail::Timeout, Err(broken)), Err(Fail::Os(broken)));
    }
}
