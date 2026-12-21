//! Côté principal : lancer un fils par le faucheur, prouver son confinement, puis lui transmettre le fichier (CM26).

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::CONTROL_FD;
use super::child_side::{EXIT_NOT_CONFINED, FILE, READY};
use super::os::{self, End, SessionOf};
use super::profile::{self, ChildRole, Proof};
use super::protocol::{self, Reply, Request};

/// Le faucheur répond sans jamais attendre un fils : au-delà, il est considéré comme perdu.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// Lancement d'un fils : `posix_spawn` peut durer, par exemple au premier contrôle d'un exécutable neuf par le système.
/// Large, car considérer le faucheur comme perdu arrête aussi tous les autres fils.
const SPAWN_REPLY_TIMEOUT: Duration = Duration::from_secs(60);
/// Du lancement à l'annonce du fils confiné (30 à 60 ms mesurées en M.1).
const READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Fin effective d'un processus tué.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);
/// Intervalle entre deux questions au faucheur pendant l'attente d'une fin.
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Étape du lancement qui a échoué.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchStage {
    /// Démarrage du faucheur.
    Reaper,
    /// Création des tubes et du canal du fils.
    Pipes,
    /// `posix_spawn` du fils par le faucheur, plafond mémoire compris.
    Spawn,
}

/// Échec du lancement d'un fils ou de la transmission du fichier. Ne porte jamais de chemin, de nom de compte ni de
/// donnée du média. Dans tous les cas le fils est tué, et jamais relancé sans confinement (CM6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnError {
    /// Chemin d'exécutable relatif, introuvable ou illisible, ou argument invalide.
    InvalidExecutable,
    LaunchFailed {
        stage: LaunchStage,
        code: Option<i32>,
    },
    /// Le faucheur ne répond plus : aucun fils ne peut plus être lancé par ce [`Launcher`].
    ReaperLost,
    /// Le système a refusé le profil de confinement au fils.
    ConfinementFailed,
    /// Le fils s'est arrêté, ou est resté muet, avant de s'annoncer.
    NotReady,
    /// Le système ne confirme pas le confinement par le profil du rôle : rien n'a été transmis.
    ConfinementNotProven(Proof),
    /// Le fichier à transmettre n'est pas un fichier ordinaire ouvert en lecture seule, ou un fichier l'a déjà été.
    FileRefused,
    /// Le fils n'a pas pu recevoir le fichier.
    FileNotSent,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SpawnError::InvalidExecutable => "exécutable du processus de lecture invalide",
            SpawnError::LaunchFailed { .. } => "échec de lancement du processus de lecture",
            SpawnError::ReaperLost => "le superviseur des processus de lecture s'est arrêté",
            SpawnError::ConfinementFailed => "le confinement du processus de lecture a été refusé par le système",
            SpawnError::NotReady => "le processus de lecture n'a pas démarré",
            SpawnError::ConfinementNotProven(_) => "le confinement du processus de lecture n'est pas prouvé",
            SpawnError::FileRefused => "seul un fichier ouvert en lecture seule peut être transmis, une seule fois",
            SpawnError::FileNotSent => "le processus de lecture n'a pas reçu le fichier",
        })
    }
}

impl std::error::Error for SpawnError {}

/// Ce qu'il faut pour lancer un fils.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    /// Chemin absolu de l'exécutable (jamais cherché dans `PATH`).
    pub exe: PathBuf,
    /// Arguments, jamais un chemin de fichier vidéo (C14).
    pub args: Vec<String>,
    /// Fixe le profil de confinement et le plafond mémoire.
    pub role: ChildRole,
}

/// Comment un fils s'est terminé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildEnd {
    /// Un dépassement du plafond mémoire apparaît comme une fin par `SIGKILL`.
    pub status: ExitStatus,
    /// Pic de l'empreinte physique sur toute la vie du fils, en octets, tenu par le noyau.
    pub peak_footprint: Option<u64>,
}

impl From<End> for ChildEnd {
    fn from(end: End) -> ChildEnd {
        ChildEnd { status: ExitStatus::from_raw(end.status), peak_footprint: end.peak_footprint }
    }
}

/// Fautes d'essai côté principal (CM26).
#[cfg(all(feature = "test-faults", debug_assertions))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchFault {
    /// Accepte un fils sans preuve : témoin non confiné, qui montre que les sondes savent voir un accès permis.
    TrustWithoutProof,
    /// Laisse au fils le temps de mourir entre son annonce et la preuve.
    PauseBeforeProof(Duration),
}

/// Lance les fils confinés, par un faucheur qui les tue tous si le principal disparaît.
#[derive(Debug, Clone)]
pub struct Launcher {
    reaper: Arc<Reaper>,
}

impl Launcher {
    /// Démarre le faucheur (`utsushi-reaper`, chemin absolu).
    pub fn start(reaper_exe: &Path) -> Result<Launcher, SpawnError> {
        let exe = executable(reaper_exe)?;
        let failed = |e: io::Error| SpawnError::LaunchFailed { stage: LaunchStage::Reaper, code: e.raw_os_error() };
        let (ours, theirs) = os::socketpair().map_err(failed)?;
        let null = File::open("/dev/null").map_err(failed)?;
        let fds = [(null.as_fd(), 0), (null.as_fd(), 1), (null.as_fd(), 2), (theirs.as_fd(), CONTROL_FD)];
        let pid = os::spawn(&exe, &[], &fds, None, SessionOf::Itself).map_err(failed)?;
        Ok(Launcher { reaper: Arc::new(Reaper { pid, control: Mutex::new(Some(ours)) }) })
    }

    /// Lance un fils et ne le rend qu'une fois son confinement prouvé par le système.
    pub fn spawn(&self, spec: &ChildSpec) -> Result<ConfinedChild, SpawnError> {
        self.spawn_with(spec, |pid, dir| profile::prove(pid, self.reaper.pid, spec.role, dir))
    }

    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn spawn_with_fault(&self, spec: &ChildSpec, fault: LaunchFault) -> Result<ConfinedChild, SpawnError> {
        self.spawn_with(spec, |pid, dir| match fault {
            LaunchFault::TrustWithoutProof => Proof::Confined,
            LaunchFault::PauseBeforeProof(pause) => {
                std::thread::sleep(pause);
                profile::prove(pid, self.reaper.pid, spec.role, dir)
            }
        })
    }

    /// Ferme le canal du faucheur, comme le ferait la mort du principal.
    #[cfg(all(feature = "test-faults", debug_assertions))]
    pub fn close_for_test(&self) {
        close(&mut self.reaper.control.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn spawn_with(
        &self,
        spec: &ChildSpec,
        prove: impl FnOnce(libc::pid_t, &str) -> Proof,
    ) -> Result<ConfinedChild, SpawnError> {
        let exe = executable(&spec.exe)?;
        let exe_dir = profile::real_exe_dir(&spec.exe).ok_or(SpawnError::InvalidExecutable)?;
        let args = spec.args.iter().map(|arg| CString::new(arg.as_str())).collect::<Result<_, _>>();
        let args = args.map_err(|_| SpawnError::InvalidExecutable)?;

        let pipes = |e: io::Error| SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: e.raw_os_error() };
        let (child_input, to_child) = io::pipe().map_err(pipes)?;
        let (from_child, child_output) = io::pipe().map_err(pipes)?;
        let (channel, child_channel) = os::socketpair().map_err(pipes)?;

        let request = Request::Spawn { role: spec.role, exe, args };
        let fds = [child_input.as_fd(), child_output.as_fd(), child_channel.as_fd()];
        let pid = match self.reaper.ask(&request, &fds)? {
            Reply::Spawned(pid) => pid,
            Reply::Failed(code) => return Err(SpawnError::LaunchFailed { stage: LaunchStage::Spawn, code }),
            _ => return Err(SpawnError::ReaperLost),
        };
        // À partir d'ici, tout retour anticipé détruit `child`, donc tue le fils.
        let mut child = ConfinedChild {
            pid,
            reaper: Arc::clone(&self.reaper),
            io: Some((File::from(OwnedFd::from(to_child)), File::from(OwnedFd::from(from_child)))),
            channel: Some(channel),
            end: None,
        };
        // Sans ces copies, la mort du fils ferme vraiment ses tubes et son canal.
        drop((child_input, child_output, child_channel));

        child.wait_ready()?;
        match prove(pid, &exe_dir) {
            Proof::Confined => Ok(child),
            proof => Err(SpawnError::ConfinementNotProven(proof)),
        }
    }
}

fn executable(path: &Path) -> Result<CString, SpawnError> {
    if !path.is_absolute() {
        return Err(SpawnError::InvalidExecutable);
    }
    CString::new(path.as_os_str().as_bytes()).map_err(|_| SpawnError::InvalidExecutable)
}

/// Le faucheur et son canal de commande, partagés par le [`Launcher`] et tous ses fils.
#[derive(Debug)]
struct Reaper {
    pid: libc::pid_t,
    /// `None` après une erreur : une réponse tardive serait prise pour celle d'une autre demande. Fermer le canal
    /// fait aussi tuer tous les fils par le faucheur.
    control: Mutex<Option<OwnedFd>>,
}

/// Coupe le canal, même si une copie du descripteur a fui : le faucheur tue ses fils et s'arrête.
fn close(control: &mut Option<OwnedFd>) {
    if let Some(sock) = control.take() {
        os::shut_down(sock.as_fd());
    }
}

impl Reaper {
    fn ask(&self, request: &Request, fds: &[BorrowedFd<'_>]) -> Result<Reply, SpawnError> {
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let sock = control.as_ref().ok_or(SpawnError::ReaperLost)?;
        let timeout = if matches!(request, Request::Spawn { .. }) { SPAWN_REPLY_TIMEOUT } else { REPLY_TIMEOUT };
        let answer = match protocol::send_request(sock.as_fd(), request, fds) {
            // Demande trop longue, refusée avant tout envoi : le canal reste sain.
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(SpawnError::InvalidExecutable),
            sent => sent.and_then(|()| protocol::receive_reply(sock.as_fd(), Instant::now() + timeout)),
        };
        answer.map_err(|_| {
            close(&mut control);
            SpawnError::ReaperLost
        })
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        close(self.control.get_mut().unwrap_or_else(PoisonError::into_inner));
        // Le tuer est le dernier recours, et seulement s'il est encore notre enfant : en cas d'erreur (récolté
        // ailleurs), son PID a pu être réattribué.
        if let Ok(None) = os::reap_within(self.pid, KILL_TIMEOUT) {
            os::kill(self.pid);
            let _ = os::reap(self.pid);
        }
    }
}

/// Un fils vivant dont le confinement a été prouvé. Il est tué quand cette valeur est détruite.
#[derive(Debug)]
pub struct ConfinedChild {
    pid: libc::pid_t,
    reaper: Arc<Reaper>,
    io: Option<(File, File)>,
    channel: Option<OwnedFd>,
    end: Option<ChildEnd>,
}

impl ConfinedChild {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Entrée et sortie standard du fils, vues du principal (écriture, lecture) ; une seule fois.
    pub fn take_io(&mut self) -> Option<(File, File)> {
        self.io.take()
    }

    /// Transmet `file`, une seule fois. Le descripteur doit être ouvert en lecture seule ; il partage sa position de
    /// lecture avec celui du principal.
    pub fn send_file(&mut self, file: &File) -> Result<(), SpawnError> {
        if !os::is_read_only_file(file.as_fd()).unwrap_or(false) {
            return Err(SpawnError::FileRefused);
        }
        let channel = self.channel.take().ok_or(SpawnError::FileRefused)?;
        os::send(channel.as_fd(), FILE, &[file.as_fd()]).map_err(|_| SpawnError::FileNotSent)
    }

    /// Attend la fin du fils, au plus `limit` ; `None` s'il tourne encore.
    pub fn wait(&mut self, limit: Duration) -> Result<Option<ChildEnd>, SpawnError> {
        let deadline = Instant::now() + limit;
        while self.end.is_none() {
            match self.reaper.ask(&Request::Poll(self.pid), &[])? {
                Reply::Ended(end) => self.end = Some(end.into()),
                Reply::Running if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                Reply::Running => return Ok(None),
                _ => return Err(SpawnError::ReaperLost),
            }
        }
        Ok(self.end)
    }

    /// Tue le fils, quel que soit son état, et attend sa fin.
    pub fn stop(&mut self) -> Result<ChildEnd, SpawnError> {
        if self.end.is_none() {
            self.reaper.ask(&Request::Kill(self.pid), &[])?;
        }
        self.wait(KILL_TIMEOUT)?.ok_or(SpawnError::ReaperLost)
    }

    fn wait_ready(&mut self) -> Result<(), SpawnError> {
        let channel = self.channel.as_ref().ok_or(SpawnError::NotReady)?;
        let mut message = [0; READY.len()];
        let deadline = Instant::now() + READY_TIMEOUT;
        if os::receive_exact(channel.as_fd(), &mut message, 0, Some(deadline)).is_ok() && &message == READY {
            return Ok(());
        }
        // Un fils qui s'arrête de lui-même ferme son canal un peu avant de finir : laisser son code apparaître.
        let end = self.wait(Duration::from_millis(500))?;
        match end.and_then(|end| end.status.code()) {
            Some(code) if code == i32::from(EXIT_NOT_CONFINED) => Err(SpawnError::ConfinementFailed),
            _ => Err(SpawnError::NotReady),
        }
    }
}

impl Drop for ConfinedChild {
    fn drop(&mut self) {
        // Faucheur perdu : son canal est fermé, il a déjà tué ses fils.
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_executable_is_refused() {
        assert_eq!(Launcher::start(Path::new("utsushi-reaper")).unwrap_err(), SpawnError::InvalidExecutable);
    }

    #[test]
    fn a_missing_reaper_is_a_typed_error() {
        let error = Launcher::start(Path::new("/absent/utsushi-reaper")).unwrap_err();
        assert_eq!(error, SpawnError::LaunchFailed { stage: LaunchStage::Reaper, code: Some(libc::ENOENT) });
    }
}
