//! Le côté second lancement : joindre l'instance et lui confier la commande, puis **attendre sa décision**.
//!
//! **Seul le serveur décide** (revue T2). Tant que la commande n'est pas partie, un délai de 2 s borne la connexion et
//! l'envoi ; si la connexion échoue ou si l'envoi a échoué **de façon certaine** (résultat final lu après l'annulation),
//! la commande n'a pas été reçue et ce lancement la traite seul. Une fois la commande envoyée, le serveur en répond à
//! lui seul : « prise » (il ouvrira le fichier **après** avoir écrit cette réponse, ce lancement sort) ou « abandonnée »
//! (il ne l'ouvrira jamais, ce lancement l'ouvre seul). **Sans décision** (garde de sécurité de 30 s écoulée, ou tube
//! rompu avant la décision), ce lancement **n'ouvre jamais seul** : l'instance a pu ou pourra l'ouvrir, il le dit et
//! sort avec un code non nul ([`Outcome::NoAnswer`]).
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
use super::wire::{self, ACCEPTED, REFUSED};
use utsushi_ui::cmdline::Command;

/// Connexion et envoi de la commande : au bout de ce délai sans qu'elle soit partie, le second lancement démarre
/// normalement (C50, C54).
pub const DEADLINE: Duration = Duration::from_secs(2);

/// Garde de sécurité, **après** l'envoi : le serveur répond en moins de 2 s quand il tourne (1,2 s de prise, 0,5 s de
/// lecture). Seul un processus serveur entièrement figé laisse ce délai courir ; à l'échéance ce lancement **n'ouvre
/// rien** (message, code non nul). Si le serveur reprend ensuite, son écriture échoue (client parti) : rien ne s'ouvre.
pub const DECISION_DEADLINE: Duration = Duration::from_secs(30);

/// Les deux bornes du second lancement.
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    /// Connexion au tube et envoi de la commande.
    pub send: Duration,
    /// Attente de la décision du serveur, une fois la commande envoyée.
    pub decision: Duration,
}

impl Default for Deadlines {
    fn default() -> Deadlines {
        Deadlines { send: DEADLINE, decision: decision_guard() }
    }
}

/// Garde de sécurité : 30 s. Crochet de test (versions de développement seulement) : `UTSUSHI_TEST_DECISION_GUARD_MS`
/// (de 100 à 30 000) la raccourcit pour éprouver la sortie sans réponse avec de vrais processus.
fn decision_guard() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(millis) = std::env::var("UTSUSHI_TEST_DECISION_GUARD_MS").ok().and_then(|text| text.parse::<u64>().ok())
    {
        return Duration::from_millis(millis.clamp(100, 30_000));
    }
    DECISION_DEADLINE
}

/// Ce qui s'est passé en essayant de joindre l'instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Le serveur a **pris** la commande (réponse explicite) : il l'ouvre, ce lancement n'a plus rien à faire.
    Forwarded,
    /// Aucun tube de ce nom : pas d'instance.
    NoInstance,
    /// La commande n'a **certainement pas** été prise : connexion échouée, envoi échoué de façon certaine, ou réponse
    /// « abandonnée » du serveur (C54). Ce lancement la traite seul.
    Unreachable,
    /// La commande a pu être reçue mais aucune décision n'est venue (garde de sécurité écoulée, tube rompu avant la
    /// décision, réponse illisible) : **ce lancement n'ouvre rien**, l'instance a pu ou pourra l'ouvrir.
    NoAnswer,
    /// Un tube existe mais n'est pas celui d'un processus de ce compte : rien n'est envoyé (C55).
    Untrusted,
    /// La commande ne peut pas voyager (chemin impossible à rendre absolu ou trop long) : ce lancement la traite seul.
    NotSent,
}

/// `session` : celle de ce processus. Le créateur du tube doit être du même compte, de la même session et d'un niveau
/// au moins moyen, sans quoi rien n'est envoyé.
pub fn forward(name: &PipeName, own: &Sid, session: u32, command: &Command, deadlines: Deadlines) -> Outcome {
    let Some(message) = encode_absolute(command) else { return Outcome::NotSent };
    let deadline = pipe_io::deadline_in(deadlines.send);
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
    // La commande est partie : seule la décision du serveur compte, plus le délai d'envoi. Le serveur n'ouvre qu'après
    // avoir écrit « prise » : sans réponse lue (garde écoulée, tube rompu), ce lancement ne sait pas si l'instance
    // ouvre, donc il n'ouvre pas.
    let mut decision = [0u8; 1];
    match pipe_io::read(&pipe, &mut decision, None, pipe_io::deadline_in(deadlines.decision)) {
        Ok(1) if decision[0] == ACCEPTED => Outcome::Forwarded,
        Ok(1) if decision[0] == REFUSED => Outcome::Unreachable,
        Ok(_) | Err(Fail::Timeout | Fail::Stopped | Fail::Os(_)) => Outcome::NoAnswer,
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
