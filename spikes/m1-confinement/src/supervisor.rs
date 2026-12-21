//! Cote principal : demande au faucheur de lancer un fils, attend qu'il se dise pret, **constate lui-meme** son
//! confinement par le systeme (`sandbox_check`), et seulement alors lui transmet le fichier (CM26). Sans preuve, le
//! fils est tue, rien n'est transmis, et l'erreur est typee.

use std::fs::File;
use std::io::Read;
use std::net::{TcpListener, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::os;
use crate::sandbox::{self, Role};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const OUTPUT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Supervisor {
    ctl: OwnedFd,
    pub reaper: libc::pid_t,
    /// Essais seulement : attente entre `READY` et la preuve (fils mort entre-temps, CM26).
    pub pause_before_proof: Option<Duration>,
    /// Banc des profils seulement (`profil.sh`) : le profil essaye differe volontairement de celui du role, seule
    /// la presence d'un confinement est exigee, pas la signature du role.
    pub confinement_only: bool,
}

pub struct Launched {
    pub pid: libc::pid_t,
    sock: OwnedFd,
    out: File,
}

/// Refus du principal, sans chemin ni donnee du media.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Le fils est mort avant de se dire pret (profil refuse : CM6).
    DiedBeforeReady(String),
    /// Le systeme ne confirme pas le confinement du fils par le profil de son role (CM26).
    ConfinementNotProven(sandbox::Proof),
    /// Preuve obtenue, mais le fils n'a pas pu recevoir le fichier (mort entre-temps).
    SendFailed(String),
    /// Le fils n'a pas fini dans le delai apres avoir recu le fichier : tue.
    Timeout,
}

#[derive(Debug)]
pub struct Report {
    pub pid: libc::pid_t,
    /// Du lancement demande au faucheur jusqu'a la preuve du confinement (seulement si elle est positive).
    pub proof: Option<Duration>,
    /// Ce que le systeme a repondu (temoins compris).
    pub proof_result: Option<sandbox::Proof>,
    /// Pic de l'empreinte physique du fils sur toute sa vie (Mio), lu par le noyau apres sa fin.
    pub peak_mib: Option<f64>,
    pub refusal: Option<Refusal>,
    pub file_sent: bool,
    pub lines: Vec<String>,
    pub status: Option<String>,
}

impl Report {
    pub fn probe(&self, name: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| l.strip_prefix(&format!("SONDE {name} ")))
    }

    pub fn fds(&self, when: &str) -> Option<&str> {
        self.lines.iter().find_map(|l| l.strip_prefix(&format!("{when} ")))
    }
}

/// Cibles des tentatives du fils : serveurs reellement prets, dossier prive, fichier media.
pub struct Targets {
    dir: PathBuf,
    pub media: PathBuf,
    tcp: TcpListener,
    udp: UdpSocket,
    _unix: UnixListener,
    unix_path: PathBuf,
    storage: PathBuf,
    /// Dossier dedie aux essais dans `~/Library/Caches`, retire au Drop.
    home_dir: PathBuf,
    home_file: PathBuf,
}

/// Dossiers des cibles d'essai du processus `pid` : temporaire et dans le dossier personnel.
pub fn target_dirs(pid: u32) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let base = std::env::temp_dir().join(format!("utsushi-m1-{pid}"));
    let home = std::path::PathBuf::from(home_dir()?).join(format!("Library/Caches/utsushi-m1-{pid}"));
    Ok((base, home))
}

/// Retire les cibles d'essai du processus `pid` (le sien, ou celui d'un principal tue par l'essai CM7).
pub fn remove_targets(pid: u32) {
    if let Ok((base, home)) = target_dirs(pid) {
        let _ = std::fs::remove_dir_all(base);
        let _ = std::fs::remove_dir_all(home);
    }
}

impl Targets {
    pub fn new() -> Result<Targets, String> {
        // Toute erreur en cours de creation retire ce qui a deja ete cree.
        Self::create().inspect_err(|_| remove_targets(std::process::id()))
    }

    fn create() -> Result<Targets, String> {
        let (base, home_dir) = target_dirs(std::process::id())?;
        std::fs::create_dir(&base).map_err(|e| format!("dossier : {e}"))?;
        let media = base.join("media.bin");
        std::fs::write(&media, b"UTSUSHI-M1 media de test\n").map_err(|e| format!("media : {e}"))?;
        let tcp = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("tcp : {e}"))?;
        let udp = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("udp : {e}"))?;
        let unix_path = base.join("s");
        let unix = UnixListener::bind(&unix_path).map_err(|e| format!("unix : {e}"))?;
        // Stockage fictif d'un autre role (CM9), et fichier fictif du dossier personnel (CM4), retires au Drop.
        let storage = base.join("stockage-autre-role");
        std::fs::write(&storage, b"donnees d'un autre role\n").map_err(|e| format!("stockage : {e}"))?;
        std::fs::create_dir_all(&home_dir).map_err(|e| format!("dossier personnel : {e}"))?;
        let home_file = home_dir.join("fichier-fictif");
        std::fs::write(&home_file, b"fictif\n").map_err(|e| format!("fichier personnel : {e}"))?;
        Ok(Targets { dir: base, media, tcp, udp, _unix: unix, unix_path, storage, home_dir, home_file })
    }

    fn go(&self, victim: libc::pid_t) -> String {
        let home = home_dir().unwrap_or_else(|_| "/var/empty".into());
        format!(
            "GO\n{victim}\n{}\n{}\n{}\n{home}\n{}\n{}\n{}\nFIN",
            self.tcp.local_addr().unwrap().port(),
            self.udp.local_addr().unwrap().port(),
            self.unix_path.display(),
            self.home_file.display(),
            self.media.display(),
            self.storage.display()
        )
    }
}

impl Drop for Targets {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(&self.home_dir);
    }
}

impl Supervisor {
    pub fn start() -> Result<Supervisor, String> {
        let (ours, theirs) = os::socketpair()?;
        let reaper = os::spawn(&["reaper".to_string()], &[(0, 0), (1, 1), (2, 2), (theirs.as_raw_fd(), 3)], None)?;
        Ok(Supervisor { ctl: ours, reaper, pause_before_proof: None, confinement_only: false })
    }

    fn request(&self, text: &str, fds: &[i32]) -> Result<String, String> {
        os::send_with_fds(self.ctl.as_raw_fd(), text.as_bytes(), fds)?;
        if !os::readable(self.ctl.as_raw_fd(), REPLY_TIMEOUT) {
            return Err("faucheur muet".into());
        }
        let (data, _) = os::recv_with_fds(self.ctl.as_raw_fd(), 0)?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    pub fn launch(&self, role: Role, fault: &str, memory_limit_mb: i32) -> Result<Launched, String> {
        let (sock, child_sock) = os::socketpair()?;
        let (out_r, out_w) = os::pipe()?;
        let reply = self.request(
            &format!("S {} {fault} {memory_limit_mb}", role.name()),
            &[child_sock.as_raw_fd(), out_w.as_raw_fd()],
        )?;
        drop((child_sock, out_w));
        let pid = reply.strip_prefix("P ").and_then(|p| p.parse().ok()).ok_or(format!("lancement : {reply}"))?;
        // SAFETY : descripteur neuf, possede ici.
        let out = unsafe { File::from_raw_fd(std::os::fd::IntoRawFd::into_raw_fd(out_r)) };
        Ok(Launched { pid, sock, out })
    }

    pub fn kill(&self, pid: libc::pid_t) -> Result<String, String> {
        Ok(self.kill_with_peak(pid)?.0)
    }

    pub fn wait(&self, pid: libc::pid_t) -> Result<String, String> {
        Ok(self.wait_with_peak(pid)?.0)
    }

    /// Statut et pic de l'empreinte physique (Mio, maximum tenu par le noyau sur toute la vie du fils).
    /// Delai, erreur ou fils inconnu : `Err`, jamais un statut ordinaire.
    pub fn kill_with_peak(&self, pid: libc::pid_t) -> Result<(String, Option<f64>), String> {
        let reply = self.request(&format!("K {pid}"), &[])?;
        parse_end(reply.strip_prefix("K ").unwrap_or(&reply))
    }

    pub fn wait_with_peak(&self, pid: libc::pid_t) -> Result<(String, Option<f64>), String> {
        let reply = self.request(&format!("W {pid}"), &[])?;
        parse_end(reply.strip_prefix("W ").unwrap_or(&reply))
    }

    /// Une session : lancement, preuve du confinement, transmission du fichier, sortie du fils. `trust_without_proof`
    /// ne sert qu'aux temoins negatifs (fils volontairement non confine, pour montrer que les sondes savent voir).
    pub fn session(
        &self,
        role: Role,
        fault: &str,
        memory_limit_mb: i32,
        targets: &Targets,
        victim: libc::pid_t,
        trust_without_proof: bool,
    ) -> Result<Report, String> {
        self.session_with(role, fault, memory_limit_mb, targets, victim, trust_without_proof, None)
    }

    /// Comme `session`, avec un second descripteur transmis apres la preuve (memoire partagee).
    #[allow(clippy::too_many_arguments)]
    pub fn session_with(
        &self,
        role: Role,
        fault: &str,
        memory_limit_mb: i32,
        targets: &Targets,
        victim: libc::pid_t,
        trust_without_proof: bool,
        extra: Option<i32>,
    ) -> Result<Report, String> {
        // Le fichier est ouvert avant le lancement : aucune erreur de preparation une fois le fils lance.
        let media = File::open(&targets.media).map_err(|e| format!("media : {e}"))?;
        let start = Instant::now();
        let mut child = self.launch(role, fault, memory_limit_mb)?;
        let mut report = Report {
            pid: child.pid,
            proof: None,
            proof_result: None,
            peak_mib: None,
            refusal: None,
            file_sent: false,
            lines: Vec::new(),
            status: None,
        };
        let ready = os::readable(child.sock.as_raw_fd(), READY_TIMEOUT)
            && matches!(os::recv_with_fds(child.sock.as_raw_fd(), 0), Ok((d, _)) if d == b"READY");
        if !ready {
            // Mort, muet ou message inattendu : arret sans condition ; le statut reel est garde par le faucheur.
            report.status = Some(self.kill(child.pid)?);
            report.refusal = Some(Refusal::DiedBeforeReady(report.status.clone().unwrap_or_default()));
            report.lines = read_lines(&mut child.out, |_| false);
            return Ok(report);
        }
        if let Some(pause) = self.pause_before_proof {
            std::thread::sleep(pause);
        }
        // Le confinement est irreversible : constate ici, il vaut pour toute la suite. Le PID reste reserve (le
        // faucheur n'attend pas ses fils de lui-meme), et seul ce fils tient l'autre bout de la socket.
        let mut proof = sandbox::prove(child.pid, self.reaper, role);
        if self.confinement_only && proof == sandbox::Proof::WrongProfile {
            proof = sandbox::Proof::Confined;
        }
        report.proof_result = Some(proof.clone());
        if proof != sandbox::Proof::Confined && !trust_without_proof {
            report.refusal = Some(Refusal::ConfinementNotProven(proof));
            report.status = Some(self.kill(child.pid)?);
            report.lines = read_lines(&mut child.out, |_| false);
            return Ok(report);
        }
        if proof == sandbox::Proof::Confined {
            report.proof = Some(start.elapsed());
        }
        let mut fds = vec![media.as_raw_fd()];
        fds.extend(extra);
        if let Err(e) = os::send_with_fds(child.sock.as_raw_fd(), targets.go(victim).as_bytes(), &fds) {
            report.refusal = Some(Refusal::SendFailed(e));
            report.status = Some(self.kill(child.pid)?);
            return Ok(report);
        }
        report.file_sent = true;
        drop(media);
        drop(child.sock);
        let stubborn = fault == "stubborn";
        report.lines = read_lines(&mut child.out, |l| stubborn && l == "OBSTINE");
        if !stubborn {
            match self.wait_with_peak(child.pid) {
                Ok((status, peak)) => {
                    report.status = Some(status);
                    report.peak_mib = peak;
                }
                // Fils qui ne finit pas dans le delai : tue, et signale comme tel (pas un statut ordinaire).
                Err(e) if e.ends_with("attente") => {
                    report.refusal = Some(Refusal::Timeout);
                    report.status = Some(self.kill(child.pid)?);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(report)
    }
}

/// Dossier personnel, meme sous un environnement vide (principal de l'essai CM7).
fn home_dir() -> Result<String, String> {
    if let Ok(home) = std::env::var("HOME") {
        return Ok(home);
    }
    // SAFETY : getpwuid rend une structure statique, lue aussitot.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_dir.is_null() {
            return Err("dossier personnel introuvable".into());
        }
        Ok(std::ffi::CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned())
    }
}

/// `<statut> <pic>` -> (statut lisible, pic en Mio). Toute autre reponse (`attente`, `erreur`, `inconnu`) : `Err`.
fn parse_end(raw: &str) -> Result<(String, Option<f64>), String> {
    let mut words = raw.split(' ');
    let status: i32 = words.next().unwrap_or("").parse().map_err(|_| format!("faucheur : {raw}"))?;
    let peak = words.next().and_then(|p| p.parse::<f64>().ok()).map(|b| b / 1048576.0);
    Ok((os::describe(status), peak))
}

/// Lit la sortie du fils ligne a ligne jusqu'a sa fin, a `stop`, ou au delai.
fn read_lines(out: &mut File, stop: impl Fn(&str) -> bool) -> Vec<String> {
    let deadline = Instant::now() + OUTPUT_TIMEOUT;
    let mut text = String::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        if !os::readable(out.as_raw_fd(), Duration::from_millis(100)) {
            continue;
        }
        match out.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
        if text.lines().any(&stop) {
            break;
        }
    }
    text.lines().map(str::to_string).collect()
}
