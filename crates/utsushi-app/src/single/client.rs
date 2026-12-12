//! Le côté second lancement : joindre l'instance, lui confier la commande, ne jamais attendre plus de 2 s.
//!
//! Avant d'envoyer quoi que ce soit, le client vérifie que le processus qui tient le tube est du même compte : un tube
//! créé d'avance par un autre compte ne reçoit jamais de chemin (C55). La connexion est ouverte au niveau
//! d'identification seulement : le serveur ne peut pas agir sous l'identité du client.
#![allow(unsafe_code)]

use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeServerProcessId, PIPE_READMODE_MESSAGE, SetNamedPipeHandleState, WaitNamedPipeW,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use super::identity::Sid;
use super::identity::Standing;
use super::io::{self as pipe_io, Fail, Handle, PipeName};
use super::wire::{self, ACCEPTED};
use utsushi_ui::cmdline::Command;

/// Le second lancement abandonne et démarre normalement au bout de ce délai (C50, C54).
pub const DEADLINE: Duration = Duration::from_secs(2);

/// Ce qui s'est passé en essayant de joindre l'instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// L'instance a pris la commande en charge : ce lancement n'a plus rien à faire.
    Forwarded,
    /// Aucun tube de ce nom : pas d'instance.
    NoInstance,
    /// Un tube existe mais ne répond pas dans les temps, ou refuse : instance bloquée (C54).
    Unreachable,
    /// Un tube existe mais n'est pas celui d'un processus de ce compte : rien n'est envoyé (C55).
    Untrusted,
    /// La commande ne peut pas voyager (chemin impossible à rendre absolu ou trop long) : ce lancement la traite seul.
    NotSent,
}

/// `session` : celle de ce processus. Le créateur du tube doit être du même compte, de la même session et d'un niveau
/// au moins moyen, sans quoi rien n'est envoyé.
pub fn forward(name: &PipeName, own: &Sid, session: u32, command: &Command, timeout: Duration) -> Outcome {
    let Some(message) = encode_absolute(command) else { return Outcome::NotSent };
    let deadline = pipe_io::deadline_in(timeout);
    let pipe = match connect(name, deadline) {
        Ok(pipe) => pipe,
        Err(outcome) => return outcome,
    };
    let Some(server_pid) = server_process(&pipe) else { return Outcome::Untrusted };
    if Sid::of_process(server_pid).as_ref() != Some(own) {
        return Outcome::Untrusted;
    }
    if !Standing::of_process(server_pid).is_some_and(|standing| standing.is_trusted_in(session)) {
        return Outcome::Untrusted;
    }
    // Le serveur est notre instance : on lui laisse le droit de passer au premier plan (sinon Windows refuse).
    // SAFETY : appel sans pointeur ; l'échec (processus parti) est sans conséquence.
    let _ = unsafe { AllowSetForegroundWindow(server_pid) };
    // SAFETY : handle de tube valide ; l'état est lu depuis `mode`, vivant pendant l'appel.
    let mode = PIPE_READMODE_MESSAGE;
    let _ = unsafe { SetNamedPipeHandleState(pipe.0, Some(&mode), None, None) };
    if pipe_io::write(&pipe, &message, None, deadline).is_err() {
        return Outcome::Unreachable;
    }
    let mut ack = [0u8; 1];
    match pipe_io::read(&pipe, &mut ack, None, deadline) {
        Ok(1) if ack[0] == ACCEPTED => Outcome::Forwarded,
        Ok(_) | Err(Fail::Timeout | Fail::Stopped | Fail::Os(_)) => Outcome::Unreachable,
    }
}

/// Le chemin est rendu absolu ici : le répertoire courant de ce processus n'a aucun sens pour l'instance.
fn encode_absolute(command: &Command) -> Option<Vec<u8>> {
    let mut command = command.clone();
    if let Some(path) = &command.open {
        command.open = Some(std::path::absolute(path).ok()?);
    }
    wire::encode(&command).ok()
}

fn connect(name: &PipeName, deadline: std::time::Instant) -> Result<Handle, Outcome> {
    loop {
        // SAFETY : `PipeName` garantit la terminaison par un zéro ; le handle rendu est fermé par `Handle`.
        let opened = unsafe {
            CreateFileW(
                name.as_pcwstr(),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match opened {
            Ok(handle) => return Ok(Handle(handle)),
            Err(error) => {
                let code = pipe_io::os_error(&error);
                if code == ERROR_FILE_NOT_FOUND {
                    return Err(Outcome::NoInstance);
                } else if code == ERROR_ACCESS_DENIED {
                    return Err(Outcome::Untrusted);
                } else if code == ERROR_PIPE_BUSY {
                    let wait = pipe_io::remaining_ms(deadline);
                    // SAFETY : `PipeName` garantit la terminaison par un zéro.
                    if wait == 0 || unsafe { !WaitNamedPipeW(name.as_pcwstr(), wait).as_bool() } {
                        return Err(Outcome::Unreachable);
                    }
                } else {
                    return Err(Outcome::Unreachable);
                }
            }
        }
    }
}

fn server_process(pipe: &Handle) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY : handle de tube valide ; `pid` est local.
    unsafe { GetNamedPipeServerProcessId(pipe.0, &mut pid) }.ok()?;
    (pid != 0).then_some(pid)
}
