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
    /// Le systeme ne confirme pas le confinement du fils (CM26).
    ConfinementNotProven(Option<bool>),
}

#[derive(Debug)]
pub struct Report {
    pub pid: libc::pid_t,
    /// Du lancement demande au faucheur jusqu'a la preuve du confinement.
    pub proof: Option<Duration>,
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
}

impl Targets {
    pub fn new() -> Result<Targets, String> {
        let base = std::env::temp_dir().join(format!("utsushi-m1-{}", std::process::id()));
        std::fs::create_dir(&base).map_err(|e| format!("dossier : {e}"))?;
        let media = base.join("media.bin");
        std::fs::write(&media, b"UTSUSHI-M1 media de test\n").map_err(|e| format!("media : {e}"))?;
        let tcp = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("tcp : {e}"))?;
        let udp = UdpSocket::bind("127.0.0.1:0").map_err(|e| format!("udp : {e}"))?;
        let unix_path = base.join("s");
        let unix = UnixListener::bind(&unix_path).map_err(|e| format!("unix : {e}"))?;
        Ok(Targets { dir: base, media, tcp, udp, _unix: unix, unix_path })
    }

    fn go(&self, victim: libc::pid_t) -> String {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/var/empty".into());
        format!(
            "GO\n{victim}\n{}\n{}\n{}\n{home}\n{home}/Library/Preferences/.GlobalPreferences.plist",
            self.tcp.local_addr().unwrap().port(),
            self.udp.local_addr().unwrap().port(),
            self.unix_path.display()
        )
    }
}

impl Drop for Targets {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Supervisor {
    pub fn start() -> Result<Supervisor, String> {
        let (ours, theirs) = os::socketpair()?;
        let reaper = os::spawn(&["reaper".to_string()], &[(0, 0), (1, 1), (2, 2), (theirs.as_raw_fd(), 3)], None)?;
        Ok(Supervisor { ctl: ours, reaper })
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
        let reply = self.request(&format!("K {pid}"), &[])?;
        Ok(status_text(reply.strip_prefix("K ").unwrap_or(&reply)))
    }

    pub fn wait(&self, pid: libc::pid_t) -> Result<String, String> {
        let reply = self.request(&format!("W {pid}"), &[])?;
        Ok(status_text(reply.strip_prefix("W ").unwrap_or(&reply)))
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
        let start = Instant::now();
        let mut child = self.launch(role, fault, memory_limit_mb)?;
        let mut report =
            Report { pid: child.pid, proof: None, refusal: None, file_sent: false, lines: Vec::new(), status: None };
        let ready = os::readable(child.sock.as_raw_fd(), READY_TIMEOUT)
            && matches!(os::recv_with_fds(child.sock.as_raw_fd(), 0), Ok((d, _)) if d == b"READY");
        if !ready {
            report.status = Some(self.wait(child.pid)?);
            report.refusal = Some(Refusal::DiedBeforeReady(report.status.clone().unwrap_or_default()));
            report.lines = read_lines(&mut child.out, |_| false);
            return Ok(report);
        }
        // Le confinement est irreversible : constate ici, il vaut pour toute la suite.
        let proof = sandbox::is_confined(child.pid);
        if proof != Some(true) && !trust_without_proof {
            report.refusal = Some(Refusal::ConfinementNotProven(proof));
            report.status = Some(self.kill(child.pid)?);
            report.lines = read_lines(&mut child.out, |_| false);
            return Ok(report);
        }
        report.proof = Some(start.elapsed());
        let media = File::open(&targets.media).map_err(|e| format!("media : {e}"))?;
        let mut fds = vec![media.as_raw_fd()];
        fds.extend(extra);
        os::send_with_fds(child.sock.as_raw_fd(), targets.go(victim).as_bytes(), &fds)?;
        report.file_sent = true;
        drop(media);
        drop(child.sock);
        let stubborn = fault == "stubborn";
        report.lines = read_lines(&mut child.out, |l| stubborn && l == "OBSTINE");
        if !stubborn {
            report.status = Some(self.wait(child.pid)?);
        }
        Ok(report)
    }
}

fn status_text(raw: &str) -> String {
    raw.parse::<i32>().map(os::describe).unwrap_or_else(|_| raw.to_string())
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
