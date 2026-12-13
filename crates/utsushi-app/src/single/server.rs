//! Le côté instance du canal : un tube nommé local, réservé au compte courant, lu avec des bornes strictes.
//!
//! Qui peut s'y connecter : la liste de contrôle d'accès (DACL protégée) n'accorde la lecture et l'écriture qu'au compte
//! courant, et l'étiquette d'intégrité (moyenne, « pas d'écriture depuis un niveau inférieur ») refuse un client bridé ;
//! `PIPE_REJECT_REMOTE_CLIENTS` ferme l'accès réseau. `FILE_FLAG_FIRST_PIPE_INSTANCE` et une seule instance du tube
//! garantissent que ce processus est le créateur : si le nom est déjà pris, il n'y a pas de canal (C55).
#![allow(unsafe_code)]

use std::io;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_PIPE_BUSY, HLOCAL, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, PIPE_READMODE_MESSAGE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT, PeekNamedPipe,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{PCWSTR, PWSTR};

use super::identity::{self, Sid, Standing};
use super::io::{self as pipe_io, Fail, Handle, PipeName};
use super::wire::{self, ACCEPTED, MAX_MESSAGE, REFUSED};
use utsushi_ui::cmdline::Command;

/// Pauses de test (versions de développement seulement ; nulles dans la version livrée).
#[derive(Debug, Clone, Copy, Default)]
struct Pauses {
    /// Entre la lecture de la commande et sa prise.
    before_take: Duration,
    /// Entre la décision et l'écriture de la réponse.
    decision: Duration,
}

/// Borne des pauses de test.
#[cfg(debug_assertions)]
const MAX_TEST_PAUSE: Duration = Duration::from_secs(5);

/// Un message qui n'arrive pas en entier dans ce délai est jeté (client lent ou muet).
pub const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// Délai donné à l'écriture de la réponse d'un octet.
const ACK_TIMEOUT: Duration = Duration::from_millis(300);
/// Délai donné au client pour raccrocher après la réponse (sans quoi la déconnexion perdrait la réponse).
const LINGER_TIMEOUT: Duration = Duration::from_millis(300);

/// Pourquoi le tube n'a pas pu être créé.
#[derive(Debug)]
pub enum CreateError {
    /// Le nom existe déjà (créé par un autre processus : second lancement simultané, ou pré-création hostile, C55).
    Taken,
    Os(io::Error),
}

/// Le tube réservé, pas encore servi : le nom est à nous dès sa création, les clients patientent dans le tube.
pub struct Listener {
    pipe: Handle,
}

impl Listener {
    /// Crée le tube `name` (nom complet de tube) pour le compte `owner`.
    pub fn create(name: &PipeName, owner: &Sid) -> Result<Listener, CreateError> {
        let sddl: Vec<u16> = access_list_text(owner).map_err(CreateError::Os)?.encode_utf16().chain([0]).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY : `sddl` est terminé par un zéro ; Windows alloue `descriptor`, libéré par `LocalFree` ci-dessous.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(|e| CreateError::Os(e.into()))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let buffer = u32::try_from(MAX_MESSAGE + 1).unwrap_or(u32::MAX);
        // SAFETY : `PipeName` garantit la terminaison par un zéro ; `attributes` et le descripteur vivent pendant l'appel.
        let created = unsafe {
            CreateNamedPipeW(
                name.as_pcwstr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16,
                buffer,
                0,
                Some(&attributes),
            )
        };
        // SAFETY : descripteur alloué par Windows plus haut, plus utilisé.
        let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        if !created.is_invalid() {
            return Ok(Listener { pipe: Handle(created) });
        }
        let error = io::Error::last_os_error();
        let code = error.raw_os_error().and_then(|c| u32::try_from(c).ok());
        if code == Some(ERROR_ACCESS_DENIED.0) || code == Some(ERROR_PIPE_BUSY.0) {
            Err(CreateError::Taken)
        } else {
            Err(CreateError::Os(error))
        }
    }

    /// La liste de contrôle d'accès **réelle** du tube créé (DACL et étiquette d'intégrité), en SDDL : sert aux tests et
    /// au diagnostic, jamais à décider.
    pub fn access_list(&self) -> io::Result<String> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY : handle de tube valide ; Windows alloue le descripteur, libéré plus bas.
        unsafe {
            let status = GetSecurityInfo(
                self.pipe.0,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                Some(&mut descriptor),
            );
            if status.0 != 0 {
                return Err(io::Error::from_raw_os_error(i32::try_from(status.0).unwrap_or(i32::MAX)));
            }
            let mut text = PWSTR::null();
            let converted = ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
                &mut text,
                None,
            );
            let result = match converted {
                Ok(()) => text.to_string().map_err(|_| io::Error::from(io::ErrorKind::InvalidData)),
                Err(error) => Err(error.into()),
            };
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            result
        }
    }

    /// Sert le tube sur un fil dédié. `handler` reçoit chaque commande valide et dit si elle est prise en charge ; il
    /// s'exécute sur le fil du serveur, jamais en parallèle de lui-même, et doit rendre la main en moins de 2 s.
    /// Variante sans exécution différée : voir [`Listener::serve_commit`] pour ce qui s'exécute après la réponse.
    pub fn serve<H>(self, handler: H) -> io::Result<Server>
    where
        H: Fn(Command) -> bool + Send + 'static,
    {
        self.serve_after(bool_handler(handler), Pauses::default())
    }

    /// Comme [`Listener::serve`], mais `handler` rend la **suite** à exécuter (`Some`) si la commande est prise.
    ///
    /// **Ce fil décide seul** : c'est lui, et non l'interface, qui écrit la réponse du second lancement, un octet
    /// (`ACCEPTED` : prise ; `REFUSED` : abandonnée ou invalide, elle ne sera jamais exécutée). **La suite (ouvrir le
    /// fichier) ne s'exécute qu'après l'écriture réussie de `ACCEPTED`** : si l'écriture échoue (client parti), la
    /// commande est abandonnée et rien ne s'ouvre. Ainsi le fichier ne s'ouvre jamais sans que le second lancement ait
    /// pu savoir qu'il est pris en charge, et celui-ci n'ouvre jamais seul une commande que l'instance a pu ouvrir.
    pub fn serve_commit<H>(self, handler: H) -> io::Result<Server>
    where
        H: Fn(Command) -> Option<Commit> + Send + 'static,
    {
        self.serve_after(handler, Pauses::default())
    }

    /// Crochet de test (versions de développement seulement) : la réponse est écrite `delay` (5 s au plus) après la
    /// décision, pour reproduire un fil de serveur lent sans dépendre de la machine.
    #[cfg(debug_assertions)]
    pub fn serve_with_decision_delay<H>(self, handler: H, delay: Duration) -> io::Result<Server>
    where
        H: Fn(Command) -> bool + Send + 'static,
    {
        self.serve_after(bool_handler(handler), Pauses { decision: delay.min(MAX_TEST_PAUSE), ..Pauses::default() })
    }

    /// Comme [`Listener::serve_commit`] avec le crochet de [`Listener::serve_with_decision_delay`].
    #[cfg(debug_assertions)]
    pub fn serve_commit_with_decision_delay<H>(self, handler: H, delay: Duration) -> io::Result<Server>
    where
        H: Fn(Command) -> Option<Commit> + Send + 'static,
    {
        self.serve_after(handler, Pauses { decision: delay.min(MAX_TEST_PAUSE), ..Pauses::default() })
    }

    /// Crochet de test (versions de développement seulement) : le fil du serveur attend `delay` (5 s au plus) entre la
    /// lecture de la commande et sa prise, comme un processus figé à cet endroit.
    #[cfg(debug_assertions)]
    pub fn serve_with_pause_before_take<H>(self, handler: H, delay: Duration) -> io::Result<Server>
    where
        H: Fn(Command) -> bool + Send + 'static,
    {
        self.serve_after(bool_handler(handler), Pauses { before_take: delay.min(MAX_TEST_PAUSE), ..Pauses::default() })
    }

    fn serve_after<H>(self, handler: H, pauses: Pauses) -> io::Result<Server>
    where
        H: Fn(Command) -> Option<Commit> + Send + 'static,
    {
        let session = identity::current_session()?;
        let stop = std::sync::Arc::new(Handle::event()?);
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("utsushi-instance".into())
            .spawn(move || serve_loop(&self.pipe, &thread_stop, session, &handler, pauses))?;
        Ok(Server { stop, thread: Some(thread) })
    }
}

/// Ce qui s'exécute après l'écriture réussie de « prise » (ouvrir le fichier).
pub type Commit = Box<dyn FnOnce() + Send>;

fn bool_handler<H: Fn(Command) -> bool + Send + 'static>(
    handler: H,
) -> impl Fn(Command) -> Option<Commit> + Send + 'static {
    move |command| handler(command).then(|| Box::new(|| {}) as Commit)
}

/// Le serveur en marche : l'arrêter (ou le laisser tomber) ferme le tube et libère le nom.
pub struct Server {
    stop: std::sync::Arc<Handle>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.signal();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// DACL protégée : lecture et écriture du compte courant seulement ; étiquette moyenne, ni lecture ni écriture depuis un
/// niveau inférieur (un processus bridé est refusé même s'il porte le même SID, et ne peut pas non plus occuper l'unique
/// instance du tube en lecture seule).
fn access_list_text(owner: &Sid) -> io::Result<String> {
    Ok(format!("D:P(A;;FRFW;;;{})S:(ML;;NRNW;;;ME)", owner.to_text()?))
}

fn serve_loop<H: Fn(Command) -> Option<Commit>>(
    pipe: &Handle,
    stop: &Handle,
    session: u32,
    handler: &H,
    pauses: Pauses,
) {
    let mut errors = 0u32;
    loop {
        match pipe_io::accept(pipe, stop) {
            Ok(()) => errors = 0,
            Err(Fail::Stopped) => break,
            Err(_) => {
                // Un échec répété d'attente de connexion ne doit pas tourner à vide.
                errors += 1;
                if errors > 8 {
                    break;
                }
                // SAFETY : tube valide.
                let _ = unsafe { DisconnectNamedPipe(pipe.0) };
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        }
        let keep_going = if client_is_trusted(pipe, session) { serve_one(pipe, stop, handler, pauses) } else { true };
        // SAFETY : tube valide ; la réponse a déjà été lue par le client ou abandonnée à l'échéance.
        let _ = unsafe { DisconnectNamedPipe(pipe.0) };
        if !keep_going {
            break;
        }
    }
}

/// Le client doit être de la session de l'instance (le nom du tube la porte) et de niveau au moins moyen : sinon rien
/// n'est lu, la connexion est coupée. Le compte, lui, est imposé par la DACL.
fn client_is_trusted(pipe: &Handle, session: u32) -> bool {
    let mut pid = 0u32;
    // SAFETY : tube connecté, `pid` est local.
    if unsafe { GetNamedPipeClientProcessId(pipe.0, &mut pid) }.is_err() || pid == 0 {
        return false;
    }
    Standing::of_process(pid).is_some_and(|standing| standing.is_trusted_in(session))
}

/// Le client a fermé son bout du tube (`ERROR_BROKEN_PIPE`). Tout autre résultat, y compris une erreur inattendue, compte
/// comme « présent » : on ne refuse pas une commande valide sur un doute.
fn client_hung_up(pipe: &Handle) -> bool {
    // SAFETY : tube connecté ; aucun tampon n'est demandé, seul l'état de la connexion est lu.
    match unsafe { PeekNamedPipe(pipe.0, None, 0, None, None, None) } {
        Ok(()) => false,
        Err(error) => pipe_io::os_error(&error) == ERROR_BROKEN_PIPE,
    }
}

/// Traite une connexion. `false` : l'arrêt a été demandé.
fn serve_one<H: Fn(Command) -> Option<Commit>>(pipe: &Handle, stop: &Handle, handler: &H, pauses: Pauses) -> bool {
    let mut buffer = vec![0u8; MAX_MESSAGE + 1];
    let read = pipe_io::read(pipe, &mut buffer, Some(stop), pipe_io::deadline_in(READ_TIMEOUT));
    let verdict: Option<Commit> = match read {
        Ok(length) => match wire::decode(&buffer[..length]) {
            Ok(command) => {
                if !pauses.before_take.is_zero() && wait_or_stop(stop, pauses.before_take) {
                    return false;
                }
                // Un client qui a raccroché a ouvert le fichier lui-même (garde de sécurité écoulée) : ne rien prendre.
                // Un incident dans le traitement de la commande ne doit pas tuer le serveur : la commande est refusée.
                if client_hung_up(pipe) {
                    None
                } else {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(command))).unwrap_or(None)
                }
            }
            Err(_) => None,
        },
        Err(Fail::Stopped) => return false,
        // Trop lent, trop grand (`ERROR_MORE_DATA`) ou rompu : jeté, avec une réponse négative si le client écoute encore.
        Err(_) => None,
    };
    let accepted = verdict.is_some();
    if !pauses.decision.is_zero() && wait_or_stop(stop, pauses.decision) {
        return false;
    }
    let byte = [if accepted { ACCEPTED } else { REFUSED }];
    match pipe_io::write(pipe, &byte, Some(stop), pipe_io::deadline_in(ACK_TIMEOUT)) {
        Ok(()) => {
            // La suite (ouvrir le fichier) n'a lieu qu'une fois « prise » écrit : si l'écriture échoue (client parti,
            // serveur figé puis repris), la commande est abandonnée et le second lancement n'a rien ouvert non plus.
            if let Some(commit) = verdict {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(commit));
            }
        }
        Err(Fail::Stopped) => return false,
        Err(_) => {}
    }
    // Attendre que le client raccroche : déconnecter avant qu'il ait lu perdrait la réponse.
    let mut hangup = [0u8; 1];
    !matches!(pipe_io::read(pipe, &mut hangup, Some(stop), pipe_io::deadline_in(LINGER_TIMEOUT)), Err(Fail::Stopped))
}

/// Attend `delay` ; `true` si l'arrêt a été demandé pendant ce temps.
fn wait_or_stop(stop: &Handle, delay: Duration) -> bool {
    let millis = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
    // SAFETY : événement valide pendant l'appel.
    let woke = unsafe { WaitForSingleObject(stop.0, millis) };
    woke == WAIT_OBJECT_0
}
