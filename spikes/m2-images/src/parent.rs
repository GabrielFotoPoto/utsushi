//! Principal : lance le fils (fichier transmis par descripteur), rendez-vous Mach authentifie par le jeton d'audit,
//! reception et revalidation de chaque IOSurface, affichage, puis liberation seulement quand la surface n'est plus
//! une source de redessin et que sa derniere lecture GPU est achevee.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CString;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;

use crate::child::{CONTINUE, HALF_WRITTEN, MEDIA_FD, REWRITE_FULL, REWRITE_NOW, REWRITE_SPLIT, REWRITTEN};
use crate::mach::{self, Attach, Parsed, ReceivePort, Received, SendRight, MACH_RCV_TIMED_OUT};
use crate::pattern::{self, Image, Seen};
use crate::proto::{self, Announce, Limits, Rejection};
use crate::sandbox::{Probe, ProbeTargets};
use crate::surface;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Chien de garde : un fils qui n'a rien envoye de recevable dans ce delai est arrete.
const WATCHDOG: Duration = Duration::from_secs(3);
const SEND_TIMEOUT_MS: u32 = 2000;

/// Affichage d'une surface. `show` et `redraw` soumettent une commande qui lit la surface et attendent sa fin ;
/// ils rendent la sortie de cette commande si la verification est active.
pub trait Display {
    fn show(&mut self, surface: &IOSurfaceRef) -> Result<Option<Image>, String>;
    /// Redessine l'image courante (pause, redimensionnement, exposition) sans la changer.
    fn redraw(&mut self, width: u32, height: u32) -> Result<Option<Image>, String>;
    /// Identifiant de la surface actuellement source de redessin.
    fn current_id(&self) -> Option<u32>;
}

/// Affichage de controle sans GPU : conversion CPU (sert a valider le protocole seul).
pub struct CpuCheck {
    current: Option<CFRetained<IOSurfaceRef>>,
}

impl CpuCheck {
    pub fn new() -> CpuCheck {
        CpuCheck { current: None }
    }
}

impl Display for CpuCheck {
    fn show(&mut self, s: &IOSurfaceRef) -> Result<Option<Image>, String> {
        self.current = Some(surface::retained(s));
        surface::to_image(s).map(Some)
    }

    fn redraw(&mut self, _w: u32, _h: u32) -> Result<Option<Image>, String> {
        self.current.as_deref().map(surface::to_image).transpose()
    }

    fn current_id(&self) -> Option<u32> {
        self.current.as_ref().map(|s| s.id())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub confine: bool,
    pub fault: Option<String>,
    pub pool: u32,
    /// Lance une sonde qui cherche la premiere surface par son identifiant global (CM14).
    pub probe_lookup: bool,
    /// Essaie d'ecrire dans la premiere surface recue (droits effectifs de l'import).
    pub try_write: bool,
    /// Pause sur l'image `n` avec redessins et redimensionnements (CM14, essai 3).
    pub pause_at: Option<u32>,
    /// Essai de chevauchement (CM14, essai 2) sur l'image `n`.
    pub overlap_at: Option<u32>,
    /// `reference` (aucune reecriture), `witness` (reecriture complete avant le redessin : temoin positif) ou
    /// `split` (redessin pendant la reecriture, entre ses deux moities).
    pub overlap_mode: String,
    /// Intrus : un autre processus envoie un bonjour au rendez-vous avant le fils.
    pub intruder: bool,
    /// Intrus tardif : apres le bonjour du fils, un autre processus cherche le nom du rendez-vous.
    pub late_intruder: bool,
    /// Ne rend aucune surface (simule un principal en pause prolongee) : borne du nombre de surfaces en vol.
    pub hold: bool,
    /// Profil Seatbelt de remplacement (decouverte).
    pub profile: Option<String>,
    /// Le fils essaie, une fois confine, de rouvrir le media par son chemin, le reseau, un lancement, une ecriture.
    pub check_confinement: bool,
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// Nombre d'images du fichier (en-tete lu par le principal).
    pub frames: u32,
    pub shown: u32,
    pub conforming: u32,
    pub mismatched: Vec<(u32, Seen)>,
    pub rejection: Option<Rejection>,
    pub foreign_messages: u32,
    /// L'intrus tardif n'a pas pu joindre le rendez-vous (nom deja retire).
    pub late_intruder_refused: Option<bool>,
    pub global_lookup_found: Option<bool>,
    pub write_allowed: Option<bool>,
    pub pause: Option<String>,
    pub pause_stable: Option<bool>,
    pub overlap: Option<String>,
    pub max_in_flight: usize,
    pub child_status: Option<i32>,
    /// Le fils etait vivant a la fin de la session et a ete tue par le principal (SIGKILL).
    pub child_killed: bool,
    /// Resultat des quatre operations tentees par le fils (ouverture par chemin, reseau, lancement, ecriture).
    pub confinement: Option<[Probe; 4]>,
}

extern "C" {
    fn posix_spawn_file_actions_addinherit_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        fd: libc::c_int,
    ) -> libc::c_int;
}

struct Spawned {
    pid: libc::pid_t,
}

impl Spawned {
    /// Tue le fils et rend son statut d'attente, et si le signal lui a bien ete remis (fils encore vivant).
    fn kill(&self) -> Result<(i32, bool), String> {
        // SAFETY : PID de notre fils, pas encore attendu.
        let delivered = unsafe { libc::kill(self.pid, libc::SIGKILL) } == 0;
        Ok((self.wait()?, delivered))
    }

    /// Attend le fils ; reprend sur EINTR, echoue sur toute autre erreur (le statut n'est jamais suppose).
    fn wait(&self) -> Result<i32, String> {
        let mut status = 0;
        loop {
            // SAFETY : PID de notre fils, attendu une seule fois.
            let rc = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if rc == self.pid {
                return Ok(status);
            }
            let err = std::io::Error::last_os_error();
            if rc == -1 && err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(format!("waitpid : {err}"));
        }
    }
}

fn check(rc: libc::c_int, what: &str) -> Result<(), String> {
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("{what} : {rc}"))
    }
}

/// Lance `exe args...` avec un environnement vide, seuls 0, 1, 2 et (s'il y a lieu) le fichier en descripteur 3.
fn spawn(args: &[&str], media: Option<&File>) -> Result<Spawned, String> {
    let exe = std::env::current_exe().map_err(|e| format!("exe : {e}"))?;
    let exe = CString::new(exe.to_string_lossy().as_bytes()).map_err(|_| "chemin")?;
    let mut owned = vec![exe.clone()];
    for a in args {
        owned.push(CString::new(*a).map_err(|_| "argument")?);
    }
    let mut argv: Vec<*mut libc::c_char> = owned.iter().map(|c| c.as_ptr() as *mut _).collect();
    argv.push(std::ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> = vec![std::ptr::null_mut()];
    let mut pid = 0;
    // SAFETY : structures initialisees puis detruites ici ; tableaux termines par un pointeur nul.
    unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        check(libc::posix_spawn_file_actions_init(&mut actions), "file_actions_init")?;
        if let Err(e) = check(libc::posix_spawnattr_init(&mut attr), "spawnattr_init") {
            libc::posix_spawn_file_actions_destroy(&mut actions);
            return Err(e);
        }
        let prepared = (|| -> Result<(), String> {
            check(
                libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short),
                "setflags",
            )?;
            // Avec CLOEXEC_DEFAULT, un descripteur garde a son numero doit etre herite explicitement (dup2 sur
            // lui-meme ne retire pas FD_CLOEXEC sur macOS).
            for fd in 0..3 {
                check(posix_spawn_file_actions_addinherit_np(&mut actions, fd), "addinherit")?;
            }
            if let Some(f) = media {
                if f.as_raw_fd() == MEDIA_FD {
                    check(posix_spawn_file_actions_addinherit_np(&mut actions, MEDIA_FD), "addinherit")?;
                } else {
                    check(libc::posix_spawn_file_actions_adddup2(&mut actions, f.as_raw_fd(), MEDIA_FD), "adddup2")?;
                }
            }
            check(
                libc::posix_spawn(&mut pid, exe.as_ptr(), &actions, &attr, argv.as_mut_ptr(), envp.as_mut_ptr()),
                "posix_spawn",
            )
        })();
        libc::posix_spawn_file_actions_destroy(&mut actions);
        libc::posix_spawnattr_destroy(&mut attr);
        prepared?;
    }
    Ok(Spawned { pid })
}

/// Dossier prive et serveur local du controle de confinement (supprimes a la fin).
struct ProbeSetup {
    targets: ProbeTargets,
    _listener: std::net::TcpListener,
}

impl ProbeSetup {
    fn new(media_path: &str) -> Result<ProbeSetup, String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("serveur local : {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let dir = std::env::temp_dir().join(format!("utsushi-m2-{}", mach::random_hex(8)));
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
            .create(&dir)
            .map_err(|e| format!("dossier prive : {e}"))?;
        let targets =
            ProbeTargets { media_path: media_path.to_string(), port, dir: dir.to_string_lossy().into_owned() };
        Ok(ProbeSetup { targets, _listener: listener })
    }
}

impl Drop for ProbeSetup {
    fn drop(&mut self) {
        let dir = std::path::Path::new(&self.targets.dir);
        let _ = std::fs::remove_file(dir.join("probe"));
        let _ = std::fs::remove_dir(dir);
    }
}

pub fn play(path: &str, options: &Options, display: &mut dyn Display) -> Result<Outcome, String> {
    let media = File::open(path).map_err(|e| format!("ouverture : {e}"))?;
    // En production, les dimensions viennent de l'analyse (processus a part), jamais du fils : ici, l'en-tete
    // borne du fichier, lu sur le descripteur meme qui sera transmis.
    let header = crate::codec::Header::read_at_start(&media)?;
    let pool = options.pool.clamp(2, 16);
    let limits = Limits::for_stream(header.width, header.height, pool as usize);
    let name = format!("fr.utsushi.spike-m2.{}.{}", std::process::id(), mach::random_hex(16));
    let meeting = ReceivePort::check_in(&name)?;
    if options.intruder {
        // L'intrus passe le premier : son bonjour doit etre ignore (PID different du fils).
        spawn(&["intrude", &name], None)?.wait()?;
    }
    let probes = options.check_confinement.then(|| ProbeSetup::new(path)).transpose()?;
    let port_arg = probes.as_ref().map(|p| p.targets.port.to_string()).unwrap_or_default();
    let mut child_args = vec!["child", "--rendezvous", &name];
    if !options.confine {
        child_args.push("--no-sandbox");
    }
    if let Some(f) = &options.fault {
        child_args.extend(["--fault", f.as_str()]);
    }
    if let Some(p) = &options.profile {
        child_args.extend(["--profile", p.as_str()]);
    }
    if let Some(p) = &probes {
        child_args.extend(["--check-confinement", path, "--probe-port", &port_arg, "--probe-dir", &p.targets.dir]);
    }
    let child = spawn(&child_args, Some(&media))?;
    drop(media);
    let mut outcome = Outcome { frames: header.frames, ..Outcome::default() };
    let result = session(meeting, &name, &child, &header, pool, &limits, options, display, &mut outcome);
    let (status, delivered) = child.kill()?;
    outcome.child_status = Some(status);
    // Tue par le principal : signal remis a un fils vivant, et fin par ce signal.
    outcome.child_killed = delivered && libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGKILL;
    drop(probes);
    match result {
        Ok(()) => Ok(outcome),
        Err(SessionError::Rejected(r)) => {
            outcome.rejection = Some(r);
            Ok(outcome)
        }
        Err(SessionError::Other(e)) => Err(e),
    }
}

enum SessionError {
    Rejected(Rejection),
    Other(String),
}

impl From<String> for SessionError {
    fn from(e: String) -> Self {
        SessionError::Other(e)
    }
}

impl From<&str> for SessionError {
    fn from(e: &str) -> Self {
        SessionError::Other(e.to_string())
    }
}

fn rejected<T>(why: &'static str) -> Result<T, SessionError> {
    Err(SessionError::Rejected(Rejection::HandleRejected(why)))
}

/// Canal du principal vers le fils et reception de ses messages.
struct Link<'a> {
    private: &'a ReceivePort,
    child_port: SendRight,
    child_pid: i32,
    /// Messages du fils recus pendant un essai, traites ensuite dans l'ordre ; borne par le nombre de surfaces.
    pending: VecDeque<Received>,
    pending_max: usize,
    foreign: u32,
}

impl Link<'_> {
    /// Prochain message du fils avant l'echeance absolue `deadline` (les messages etrangers ne la repoussent pas).
    fn next(&mut self, deadline: Instant) -> Result<Received, SessionError> {
        if let Some(m) = self.pending.pop_front() {
            return Ok(m);
        }
        loop {
            let m = match self.private.receive(deadline) {
                Ok(m) => m,
                Err(MACH_RCV_TIMED_OUT) => return Err(SessionError::Other("fils muet (chien de garde)".into())),
                // Toute autre erreur (message partiel compris) est une faute : la session s'arrete.
                Err(kr) => return Err(SessionError::Other(format!("reception : {kr:#x}"))),
            };
            if m.sender_pid() == Some(self.child_pid) {
                return Ok(m);
            }
            self.foreign += 1;
        }
    }

    /// Attend le message `id` du fils (sans droit) ; les autres messages du fils sont mis de cote.
    fn wait_for(&mut self, id: i32) -> Result<Parsed, SessionError> {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            let m = match self.private.receive(deadline) {
                Ok(m) => m,
                Err(kr) => return Err(SessionError::Other(format!("attente du message {id} : {kr:#x}"))),
            };
            if m.sender_pid() != Some(self.child_pid) {
                self.foreign += 1;
            } else if m.id() == id {
                return m.parse(0).or_else(|_| rejected("message hors protocole"));
            } else if self.pending.len() >= self.pending_max {
                return rejected("trop de messages en attente");
            } else {
                self.pending.push_back(m);
            }
        }
    }

    fn send(&self, id: i32, payload: &[u32]) -> Result<(), String> {
        mach::send(&self.child_port, id, Attach::None, payload, SEND_TIMEOUT_MS)
            .map_err(|kr| format!("envoi du message {id} : {kr:#x}"))
    }
}

#[allow(clippy::too_many_arguments)]
fn session(
    meeting: ReceivePort,
    name: &str,
    child: &Spawned,
    header: &crate::codec::Header,
    pool: u32,
    limits: &Limits,
    options: &Options,
    display: &mut dyn Display,
    outcome: &mut Outcome,
) -> Result<(), SessionError> {
    // Rendez-vous : seul le bonjour du fils lance (PID du jeton d'audit) est accepte, avant une echeance fixe.
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let child_port = loop {
        let m = meeting.receive(deadline).map_err(|kr| format!("bonjour attendu : {kr:#x}"))?;
        if m.sender_pid() != Some(child.pid) {
            outcome.foreign_messages += 1;
            continue;
        }
        match m.parse(1) {
            Ok(Parsed { id: proto::HELLO, port: Some(port), .. }) => break port,
            _ => return rejected("bonjour hors protocole"),
        }
    };
    // Le nom disparait des que le fils s'est presente : plus aucun processus ne peut joindre le rendez-vous.
    drop(meeting);
    if options.late_intruder {
        let status = spawn(&["intrude", name], None)?.wait()?;
        // Codes dedies exiges : 10 = nom introuvable (refuse), 11 = bonjour envoye ; tout autre statut invalide.
        outcome.late_intruder_refused = match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
            (true, 10) => Some(true),
            (true, 11) => Some(false),
            _ => return Err(SessionError::Other(format!("intrus tardif anormal (statut {status:#x})"))),
        };
    }
    let private = ReceivePort::new()?;
    mach::send(
        &child_port,
        proto::WELCOME,
        Attach::MakeSend(private.name()),
        &[pool, header.width, header.height],
        SEND_TIMEOUT_MS,
    )
    .map_err(|kr| format!("accueil : {kr:#x}"))?;
    let mut link = Link {
        private: &private,
        child_port,
        child_pid: child.pid,
        pending: VecDeque::new(),
        pending_max: limits.in_flight + 2,
        foreign: 0,
    };
    let result = receive_frames(&mut link, header, limits, options, display, outcome);
    outcome.foreign_messages += link.foreign;
    result
}

fn receive_frames(
    link: &mut Link,
    header: &crate::codec::Header,
    limits: &Limits,
    options: &Options,
    display: &mut dyn Display,
    outcome: &mut Outcome,
) -> Result<(), SessionError> {
    let mut in_flight: BTreeMap<u32, CFRetained<IOSurfaceRef>> = BTreeMap::new();
    let mut current: Option<u32> = None;
    let mut expected_seq = 1u32;
    let mut releases = 0u32;
    let mut paused: Option<Paused> = None;
    loop {
        let m = link.next(Instant::now() + WATCHDOG)?;
        match m.id() {
            proto::ANNOUNCE => {
                let Ok(parsed) = m.parse(1) else { return rejected("annonce hors protocole") };
                let announce = Announce::from_words(&parsed.payload);
                // Controles qui ne demandent pas la surface, avant de resoudre le port.
                if announce.seq != expected_seq {
                    return rejected("sequence hors ordre");
                }
                expected_seq += 1;
                if announce.seq > header.frames {
                    return rejected("annonce au-dela du nombre d'images");
                }
                if in_flight.len() >= limits.in_flight {
                    return rejected("trop de surfaces en vol");
                }
                let port = parsed.port.expect("parse(1) rend un port");
                let s = surface::from_port(port.name());
                drop(port);
                let Some(s) = s else { return rejected("le port n'est pas une IOSurface") };
                if in_flight.values().any(|f| f.id() == s.id()) {
                    return rejected("surface encore en vol reannoncee");
                }
                if let Some(p) = paused.as_mut().filter(|p| p.released_at.is_some() && p.surface == s.id()) {
                    // La surface de la pause revient : le fils dit avoir recu `releases_seen` liberations quand il
                    // l'a annoncee. Reutilisation prouvee seulement si la liberation de la pause en fait partie ;
                    // sinon l'annonce etait deja partie avant le signal, et l'essai echoue.
                    p.reused = announce.releases_seen >= p.release_index;
                    p.reused_early |= !p.reused;
                }
                let mut observed = surface::observe(&s);
                proto::validate(&announce, &observed, limits).map_err(SessionError::Rejected)?;
                if surface::read_offsets(&s, &mut observed).is_err() {
                    return rejected("surface illisible");
                }
                proto::validate_extents(&observed).map_err(SessionError::Rejected)?;
                if outcome.shown == 0 {
                    first_surface_checks(&s, options, outcome)?;
                }
                let image = display.show(&s)?;
                outcome.shown += 1;
                match image.as_ref().map(Image::classify) {
                    Some(Seen::Frame(k)) if k == announce.number => outcome.conforming += 1,
                    Some(other) => outcome.mismatched.push((announce.number, other)),
                    None => {}
                }
                in_flight.insert(announce.seq, s);
                outcome.max_in_flight = outcome.max_in_flight.max(in_flight.len());
                // La surface precedente n'est plus source de redessin et sa derniere lecture GPU est achevee
                // (`show` attend la fin de la commande) : elle peut etre rendue au fils.
                if let Some(previous) = current.replace(announce.seq) {
                    if !options.hold {
                        in_flight.remove(&previous);
                        link.send(proto::RELEASE, &[previous])?;
                        releases += 1;
                        if let Some(p) = paused.as_mut().filter(|p| p.seq == previous) {
                            p.released_at = Some(outcome.shown);
                            p.release_index = releases;
                        }
                    }
                }
                if options.pause_at == Some(announce.number) {
                    let releases_before = releases;
                    let id = in_flight.get(&announce.seq).map(|f| f.id()).unwrap_or_default();
                    let report = pause_checks(display, header, image.as_ref())?;
                    // Le fils a continue de decoder pendant la pause : ses annonces attendent, et il attend une
                    // liberation qui ne vient pas.
                    let waiting = link.private.queued()? as usize + link.pending.len();
                    let none_released = releases == releases_before;
                    outcome.pause_stable = Some(report.0 && none_released);
                    outcome.pause = Some(format!(
                        "{} ; aucune liberation pendant la pause : {none_released} ; annonces du fils en attente : \
                         {waiting}",
                        report.1
                    ));
                    paused = Some(Paused {
                        seq: announce.seq,
                        surface: id,
                        shown_at: outcome.shown,
                        released_at: None,
                        release_index: 0,
                        reused: false,
                        reused_early: false,
                    });
                }
                if options.overlap_at == Some(announce.number) {
                    let reference = image.as_ref().ok_or("essai de chevauchement : verification requise")?;
                    outcome.overlap = Some(overlap_check(display, link, announce.seq, header, reference, options)?);
                }
            }
            proto::END => {
                let Ok(end) = m.parse(0) else { return rejected("fin hors protocole") };
                if end.payload[1] == 1 {
                    outcome.confinement = Some([2, 3, 4, 5].map(|i| Probe::from_word(end.payload[i])));
                }
                break;
            }
            _ => return rejected("message hors protocole"),
        }
    }
    if let (Some(p), Some(stable)) = (paused, outcome.pause_stable) {
        // Apres la reprise : liberee seulement une fois la suivante affichee, puis reutilisee par le decodeur.
        let released_after = p.released_at.is_some_and(|at| at > p.shown_at);
        outcome.pause_stable = Some(stable && released_after && p.reused && !p.reused_early);
        if let Some(text) = outcome.pause.as_mut() {
            text.push_str(&format!(
                " ; liberee apres la reprise : {released_after} (image {:?}) ; reutilisee apres reception de sa \
                 liberation : {}",
                p.released_at,
                p.reused && !p.reused_early
            ));
        }
    }
    // Fin : l'image courante reste affichee ; les autres sont rendues.
    for seq in in_flight.keys().copied().filter(|s| Some(*s) != current).collect::<Vec<_>>() {
        let _ = link.send(proto::RELEASE, &[seq]);
    }
    Ok(())
}

/// Suivi de l'image mise en pause, jusqu'a sa liberation et sa reutilisation.
#[derive(Clone, Copy)]
struct Paused {
    seq: u32,
    surface: u32,
    shown_at: u32,
    released_at: Option<u32>,
    /// Rang de la liberation de cette surface parmi toutes les liberations envoyees (1 = la premiere).
    release_index: u32,
    reused: bool,
    /// La surface est revenue dans une annonce partie avant que le fils ait recu sa liberation.
    reused_early: bool,
}

fn first_surface_checks(s: &IOSurfaceRef, options: &Options, outcome: &mut Outcome) -> Result<(), String> {
    if options.probe_lookup {
        let id = s.id().to_string();
        let status = spawn(&["probe-lookup", &id], None)?.wait()?;
        // Codes dedies exiges : 10 = surface introuvable, 11 = trouvee ; tout autre statut invalide l'essai.
        outcome.global_lookup_found = match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
            (true, 10) => Some(false),
            (true, 11) => Some(true),
            _ => return Err(format!("sonde de recherche anormale (statut {status:#x})")),
        };
    }
    if options.try_write {
        outcome.write_allowed = Some(surface::try_write(s));
    }
    Ok(())
}

/// Pause : l'image courante est redessinee, y compris a d'autres tailles, pendant que le fils continue de decoder.
/// Stable si chaque redessin a une taille donnee rend exactement les memes pixels, si le redessin a la taille
/// d'origine rend les pixels affiches, et si la surface source ne change pas. L'appelant verifie en plus
/// qu'aucune liberation n'est emise pendant la pause, ni pour cette image avant l'affichage de la suivante.
fn pause_checks(
    display: &mut dyn Display,
    header: &crate::codec::Header,
    shown: Option<&Image>,
) -> Result<(bool, String), String> {
    let (w, h) = (header.width, header.height);
    let id = display.current_id();
    let shown = shown.ok_or("pause : verification requise")?;
    let mut stable = display.redraw(w, h)?.as_ref() == Some(shown);
    let mut redraws = 1;
    // Trois tailles distinctes ; la taille d'origine revient a la fin et doit redonner l'image affichee.
    for (pw, ph) in [(w, h), (w / 2, h / 2), (w * 3 / 4, h * 3 / 4), (w, h)] {
        let reference = display.redraw(pw, ph)?;
        redraws += 1;
        if (pw, ph) == (w, h) {
            stable &= reference.as_ref() == Some(shown);
        }
        for _ in 0..5 {
            // Le fils a le temps de remplir ses surfaces libres et d'attendre une liberation.
            std::thread::sleep(Duration::from_millis(20));
            stable &= display.redraw(pw, ph)? == reference;
            redraws += 1;
        }
    }
    stable &= display.current_id() == id;
    Ok((stable, format!("{redraws} redessins a 3 tailles, surface {id:?}, pixels identiques : {stable}")))
}

/// Essai de chevauchement (CM14, essai 2, et exigence de protocole M.2). La lecture mesuree est la commande
/// d'affichage elle-meme (`redraw`, meme pipeline que `show`), et sa sortie est comparee pixel par pixel. En mode
/// `split`, l'ordre est etabli par causalite, sans horloge : le fils, verrou en ecriture tenu, a ecrit la moitie
/// haute avant d'envoyer HALF_WRITTEN ; le principal redessine et attend la fin du GPU, puis envoie CONTINUE ; le
/// fils n'ecrit la moitie basse qu'apres. Un redessin final, apres REWRITTEN, verifie que la moitie basse a bien
/// change apres la lecture.
fn overlap_check(
    display: &mut dyn Display,
    link: &mut Link,
    seq: u32,
    header: &crate::codec::Header,
    reference: &Image,
    options: &Options,
) -> Result<String, SessionError> {
    let (w, h) = (header.width, header.height);
    let witness = pattern::witness_rgb();
    let redraw = |display: &mut dyn Display| -> Result<Image, SessionError> {
        Ok(display.redraw(w, h)?.ok_or("verification requise")?)
    };
    let report = match options.overlap_mode.as_str() {
        "reference" => {
            let out = redraw(display)?;
            format!("mode reference : ecarts a l'image affichee {}", out.mismatches(|x, y| reference.pixel(x, y)))
        }
        "witness" => {
            link.send(REWRITE_NOW, &[seq, REWRITE_FULL])?;
            link.wait_for(REWRITTEN)?;
            let out = redraw(display)?;
            format!("mode witness : ecarts au temoin complet {}", out.mismatches(|_, _| witness))
        }
        "split" => {
            link.send(REWRITE_NOW, &[seq, REWRITE_SPLIT])?;
            link.wait_for(HALF_WRITTEN)?;
            let during = redraw(display)?;
            link.send(CONTINUE, &[])?;
            link.wait_for(REWRITTEN)?;
            let after = redraw(display)?;
            let half = h as usize / 2;
            let composite = during.mismatches(|x, y| if y < half { witness } else { reference.pixel(x, y) });
            let unchanged = during.mismatches(|x, y| reference.pixel(x, y));
            format!(
                "mode split : ecarts a l'image composite (haut temoin, bas d'origine) {composite}, ecarts a l'image \
                 d'origine {unchanged}, ecarts au temoin complet apres la reecriture {}",
                after.mismatches(|_, _| witness)
            )
        }
        _ => return Err(SessionError::Other("--overlap-mode reference | witness | split".into())),
    };
    Ok(report)
}

/// `intrude <nom>` : processus etranger qui envoie un bonjour au rendez-vous (doit etre ignore).
/// Rend `false` si le rendez-vous est introuvable (nom retire), `true` si le bonjour a ete envoye.
pub fn intrude(name: &str) -> Result<bool, String> {
    let me = ReceivePort::new()?;
    let meeting = match mach::look_up(name) {
        Ok(m) => m,
        Err(e) if e.contains("0x44e") => {
            eprintln!("{e}");
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    mach::send(&meeting, proto::HELLO, Attach::MakeSend(me.name()), &[], SEND_TIMEOUT_MS)
        .map_err(|kr| format!("{kr:#x}"))?;
    Ok(true)
}
