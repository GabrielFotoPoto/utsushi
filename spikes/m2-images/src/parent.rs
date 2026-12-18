//! Principal : lance le fils (fichier transmis par descripteur), rendez-vous Mach authentifie par le jeton d'audit,
//! reception et revalidation de chaque IOSurface, affichage, puis liberation seulement quand la surface n'est plus
//! une source de redessin et que sa derniere lecture GPU est achevee.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::os::fd::AsRawFd;

use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;

use crate::child::{MEDIA_FD, REWRITE_NOW, REWRITE_STARTED, REWRITTEN};
use crate::gpu::GatedRead;
use crate::mach::{self, ReceivePort, MACH_MSG_TYPE_MAKE_SEND, MACH_RCV_TIMED_OUT};
use crate::pattern::Seen;
use crate::proto::{self, Announce, Limits, Rejection};
use crate::surface;

const HELLO_TIMEOUT_MS: u32 = 5000;
/// Chien de garde : un fils muet plus longtemps est arrete.
const WATCHDOG_MS: u32 = 3000;
const SEND_TIMEOUT_MS: u32 = 2000;

/// Affichage d'une surface. `show` soumet une commande qui lit la surface et attend sa fin.
pub trait Display {
    fn show(&mut self, surface: &IOSurfaceRef) -> Result<Option<Seen>, String>;
    /// Redessine l'image courante (pause, redimensionnement, exposition) sans la changer.
    fn redraw(&mut self, width: u32, height: u32) -> Result<Option<Seen>, String>;
    /// Lecture de l'image courante bloquee sur un evenement (essai de chevauchement) ; `None` sans GPU.
    fn gated(&mut self) -> Option<Result<GatedRead, String>> {
        None
    }
}

/// Affichage de controle sans GPU : relecture CPU (sert a valider le protocole seul).
pub struct CpuCheck {
    current: Option<CFRetained<IOSurfaceRef>>,
}

impl CpuCheck {
    pub fn new() -> CpuCheck {
        CpuCheck { current: None }
    }
}

impl Display for CpuCheck {
    fn show(&mut self, s: &IOSurfaceRef) -> Result<Option<Seen>, String> {
        // SAFETY : surface valide ; on prend une reference de plus.
        self.current = Some(unsafe { CFRetained::retain(std::ptr::NonNull::from(s)) });
        surface::classify(s).map(Some)
    }

    fn redraw(&mut self, _w: u32, _h: u32) -> Result<Option<Seen>, String> {
        match &self.current {
            Some(s) => surface::classify(s).map(Some),
            None => Ok(None),
        }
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
    /// Essai de chevauchement (CM14, essai 2) : sur l'image `n`, demande au fils de reecrire la surface.
    pub overlap_at: Option<u32>,
    /// `reference` (aucune reecriture), `witness` (reecriture achevee avant la lecture : temoin positif) ou
    /// `concurrent` (reecriture lente, lecture debloquee pendant l'ecriture).
    pub overlap_mode: String,
    /// Intrus : un autre processus envoie un bonjour au rendez-vous avant le fils.
    pub intruder: bool,
    /// Ne rend aucune surface (simule un principal en pause prolongee) : borne du nombre de surfaces en vol.
    pub hold: bool,
    /// Profil Seatbelt de remplacement (decouverte).
    pub profile: Option<String>,
    /// Le fils essaie, une fois confine, de rouvrir le media par son chemin, le reseau, un lancement, une ecriture.
    pub check_confinement: bool,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub shown: u32,
    pub conforming: u32,
    pub mismatched: Vec<(u32, Seen)>,
    pub rejection: Option<Rejection>,
    pub foreign_messages: u32,
    pub global_lookup_found: Option<bool>,
    pub write_allowed: Option<bool>,
    pub pause_stable: Option<bool>,
    pub overlap: Option<String>,
    pub max_in_flight: usize,
    pub child_status: Option<i32>,
    /// Bits des operations refusees au fils confine (sandbox::DENIED_*), si le controle a ete demande.
    pub confinement_denied: Option<u32>,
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
    fn kill(&self) -> i32 {
        let mut status = 0;
        // SAFETY : PID de notre fils, attendu une seule fois.
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::waitpid(self.pid, &mut status, 0);
        }
        status
    }
}

/// Lance `exe args...` avec un environnement vide, seuls 0, 1, 2 et (s'il y a lieu) le fichier en descripteur 3.
fn spawn(args: &[&str], media: Option<&File>) -> Result<Spawned, String> {
    let exe = std::env::current_exe().map_err(|e| format!("exe : {e}"))?;
    let exe = CString::new(exe.to_string_lossy().as_bytes()).map_err(|_| "chemin")?;
    let owned: Vec<CString> =
        std::iter::once(exe.clone()).chain(args.iter().map(|a| CString::new(*a).unwrap())).collect();
    let mut argv: Vec<*mut libc::c_char> = owned.iter().map(|c| c.as_ptr() as *mut _).collect();
    argv.push(std::ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> = vec![std::ptr::null_mut()];
    let mut pid = 0;
    // SAFETY : structures initialisees et detruites ici ; tableaux termines par un pointeur nul.
    unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        libc::posix_spawn_file_actions_init(&mut actions);
        libc::posix_spawnattr_init(&mut attr);
        libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short);
        // Avec CLOEXEC_DEFAULT, un descripteur garde a son numero doit etre herite explicitement (dup2 sur
        // lui-meme ne retire pas FD_CLOEXEC sur macOS).
        for fd in 0..3 {
            posix_spawn_file_actions_addinherit_np(&mut actions, fd);
        }
        if let Some(f) = media {
            if f.as_raw_fd() == MEDIA_FD {
                posix_spawn_file_actions_addinherit_np(&mut actions, MEDIA_FD);
            } else {
                libc::posix_spawn_file_actions_adddup2(&mut actions, f.as_raw_fd(), MEDIA_FD);
            }
        }
        let rc = libc::posix_spawn(&mut pid, exe.as_ptr(), &actions, &attr, argv.as_mut_ptr(), envp.as_mut_ptr());
        libc::posix_spawn_file_actions_destroy(&mut actions);
        libc::posix_spawnattr_destroy(&mut attr);
        if rc != 0 {
            return Err(format!("posix_spawn : {rc}"));
        }
    }
    Ok(Spawned { pid })
}

/// Dimensions du fichier : en production elles viennent de l'analyse (processus a part), jamais du fils.
fn analysed_size(path: &str) -> Result<(u32, u32), String> {
    let s =
        crate::codec::Stream::read_from(&mut std::io::BufReader::new(File::open(path).map_err(|e| e.to_string())?))?;
    Ok((s.width, s.height))
}

pub fn play(path: &str, options: &Options, display: &mut dyn Display) -> Result<Outcome, String> {
    let (width, height) = analysed_size(path)?;
    let pool = options.pool.clamp(1, 16);
    let limits = Limits::for_stream(width, height, pool as usize);
    let media = File::open(path).map_err(|e| format!("ouverture : {e}"))?;
    let name = format!("fr.utsushi.spike-m2.{}.{}", std::process::id(), mach::random_hex(16));
    let meeting = ReceivePort::check_in(&name)?;
    let intruder = if options.intruder { Some(spawn(&["intrude", &name], None)?) } else { None };
    if let Some(i) = &intruder {
        // L'intrus passe le premier : son bonjour doit etre ignore (PID different du fils).
        let mut status = 0;
        unsafe { libc::waitpid(i.pid, &mut status, 0) };
    }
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
    if options.check_confinement {
        child_args.extend(["--check-confinement", path]);
    }
    let child = spawn(&child_args, Some(&media))?;
    drop(media);
    let mut outcome = Outcome::default();
    let result = session(meeting, &child, width, height, pool, &limits, options, display, &mut outcome);
    let status = child.kill();
    outcome.child_status = Some(status);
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

#[allow(clippy::too_many_arguments)]
fn session(
    meeting: ReceivePort,
    child: &Spawned,
    width: u32,
    height: u32,
    pool: u32,
    limits: &Limits,
    options: &Options,
    display: &mut dyn Display,
    outcome: &mut Outcome,
) -> Result<(), SessionError> {
    // Rendez-vous : seul le bonjour du fils lance (PID du jeton d'audit) est accepte.
    let child_port = loop {
        let (message, pid) = meeting.receive(HELLO_TIMEOUT_MS).map_err(|kr| format!("bonjour attendu : {kr:#x}"))?;
        match (pid == child.pid, message.header.id, mach::carried_send_right(&message)) {
            (true, proto::HELLO, Some(port)) => break port,
            _ => {
                outcome.foreign_messages += 1;
                mach::destroy(message);
            }
        }
    };
    let private = ReceivePort::new()?;
    mach::send(
        child_port,
        proto::WELCOME,
        Some((private.0, MACH_MSG_TYPE_MAKE_SEND)),
        &[pool, width, height],
        SEND_TIMEOUT_MS,
    )
    .map_err(|kr| format!("accueil : {kr:#x}"))?;
    let mut in_flight: BTreeMap<u32, CFRetained<IOSurfaceRef>> = BTreeMap::new();
    let mut current: Option<u32> = None;
    let release = |seq: u32| mach::send(child_port, proto::RELEASE, None, &[seq], SEND_TIMEOUT_MS);
    // Messages recus pendant un essai (chevauchement) et a traiter ensuite, dans l'ordre.
    let mut pending: std::collections::VecDeque<(mach::Message, i32)> = Default::default();
    loop {
        let next = match pending.pop_front() {
            Some(m) => Ok(m),
            None => private.receive(WATCHDOG_MS),
        };
        let (message, pid) = match next {
            Ok(m) => m,
            Err(MACH_RCV_TIMED_OUT) => return Err(SessionError::Other("fils muet (chien de garde)".into())),
            Err(kr) => return Err(SessionError::Other(format!("reception : {kr:#x}"))),
        };
        if pid != child.pid {
            outcome.foreign_messages += 1;
            mach::destroy(message);
            continue;
        }
        match message.header.id {
            proto::ANNOUNCE => {
                let announce = Announce::from_words(&message.payload);
                let Some(port) = mach::carried_send_right(&message) else {
                    mach::destroy(message);
                    return Err(SessionError::Rejected(Rejection::HandleRejected("annonce sans port")));
                };
                let s = surface::from_port(port);
                mach::release_send(port);
                let s =
                    s.ok_or(SessionError::Rejected(Rejection::HandleRejected("le port n'est pas une IOSurface")))?;
                if in_flight.len() >= limits.in_flight {
                    return Err(SessionError::Rejected(Rejection::HandleRejected("trop de surfaces en vol")));
                }
                if in_flight.values().any(|f| f.id() == s.id()) {
                    return Err(SessionError::Rejected(Rejection::HandleRejected("surface encore en vol reannoncee")));
                }
                proto::validate(&announce, &surface::observe(&s), limits).map_err(SessionError::Rejected)?;
                if outcome.shown == 0 {
                    first_surface_checks(&s, options, outcome)?;
                }
                let seen = display.show(&s)?;
                outcome.shown += 1;
                match seen {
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
                        release(previous).map_err(|kr| format!("liberation : {kr:#x}"))?;
                    }
                }
                if options.pause_at == Some(announce.number) {
                    pause_checks(display, width, height, outcome)?;
                }
                if options.overlap_at == Some(announce.number) {
                    outcome.overlap = Some(overlap_check(
                        display,
                        &private,
                        child_port,
                        child.pid,
                        announce.seq,
                        announce.number,
                        &options.overlap_mode,
                        &mut pending,
                    )?);
                }
            }
            proto::END => {
                if options.check_confinement {
                    outcome.confinement_denied = Some(message.payload[1]);
                }
                break;
            }
            _ => mach::destroy(message),
        }
    }
    // Fin : l'image courante reste affichee ; les autres sont rendues.
    for seq in in_flight.keys().copied().filter(|s| Some(*s) != current).collect::<Vec<_>>() {
        let _ = release(seq);
    }
    Ok(())
}

fn first_surface_checks(s: &IOSurfaceRef, options: &Options, outcome: &mut Outcome) -> Result<(), String> {
    if options.probe_lookup {
        let id = s.id().to_string();
        let probe = spawn(&["probe-lookup", &id], None)?;
        let mut status = 0;
        // SAFETY : PID de la sonde, attendu une fois.
        unsafe { libc::waitpid(probe.pid, &mut status, 0) };
        // Code 0 : surface absente ; 3 : trouvee.
        outcome.global_lookup_found = Some(libc::WEXITSTATUS(status) == 3);
    }
    if options.try_write {
        outcome.write_allowed = Some(surface::try_write(s));
    }
    Ok(())
}

/// Pause : l'image courante est redessinee, y compris a d'autres tailles. Aucune liberation n'est emise pendant
/// la pause (rien n'est recu ni rendu au fils) : l'image affichee ne peut pas etre reutilisee.
fn pause_checks(display: &mut dyn Display, width: u32, height: u32, outcome: &mut Outcome) -> Result<(), String> {
    let reference = display.redraw(width, height)?;
    let mut stable = true;
    for (w, h) in [(width, height), (width / 2, height / 2), (width * 3 / 4, height * 3 / 4), (width, height)] {
        for _ in 0..5 {
            stable &= display.redraw(w, h)? == reference;
        }
    }
    outcome.pause_stable = Some(stable && matches!(reference, Some(Seen::Frame(_))));
    Ok(())
}

/// Essai de chevauchement (CM14, essai 2, et exigence de protocole M.2). La lecture est une commande Metal bloquee
/// sur un evenement : elle ne peut pas commencer avant le deblocage (instant CPU `t_open`) et finit avant
/// l'instant GPU de fin. L'ordre lecture / ecriture est demontre par ces instants et ceux du fils, sinon l'essai
/// est invalide. La sortie de cette commande est comparee a l'image de reference.
#[allow(clippy::too_many_arguments)]
fn overlap_check(
    display: &mut dyn Display,
    private: &ReceivePort,
    child_port: mach::mach_port_t,
    child_pid: i32,
    seq: u32,
    number: u32,
    mode: &str,
    pending: &mut std::collections::VecDeque<(mach::Message, i32)>,
) -> Result<String, String> {
    let read = display.gated().ok_or("essai de chevauchement : rendu Metal requis")??;
    let mut wait = |id: i32| -> Result<mach::Message, String> {
        loop {
            let (m, pid) = private.receive(WATCHDOG_MS).map_err(|kr| format!("attente du fils : {kr:#x}"))?;
            if pid == child_pid && m.header.id == id {
                return Ok(m);
            }
            // Les annonces arrivees entre-temps sont traitees apres l'essai, sans en perdre aucune.
            pending.push_back((m, pid));
        }
    };
    let us = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
    let (t_open, write) = match mode {
        "reference" => (read.release(), None),
        "witness" => {
            mach::send(child_port, REWRITE_NOW, None, &[seq, 0], SEND_TIMEOUT_MS).map_err(|kr| format!("{kr:#x}"))?;
            let done = wait(REWRITTEN)?;
            let t = read.release();
            (t, Some((us(done.payload[0], done.payload[1]), us(done.payload[2], done.payload[3]))))
        }
        "concurrent" => {
            mach::send(child_port, REWRITE_NOW, None, &[seq, 1], SEND_TIMEOUT_MS).map_err(|kr| format!("{kr:#x}"))?;
            let started = wait(REWRITE_STARTED)?;
            // Le fils ecrit par bandes pendant environ 180 ms : on debloque la lecture vers le milieu.
            std::thread::sleep(std::time::Duration::from_millis(60));
            let t = read.release();
            let done = wait(REWRITTEN)?;
            let _ = started;
            (t, Some((us(done.payload[0], done.payload[1]), us(done.payload[2], done.payload[3]))))
        }
        _ => return Err("--overlap-mode reference | witness | concurrent".into()),
    };
    let (seen, gpu_start, gpu_end) = read.finish();
    let read_start = t_open.max(gpu_start);
    let order = match write {
        None => "aucune ecriture".to_string(),
        Some((ws, we)) if we <= t_open => {
            format!("ecriture [{ws}, {we}] achevee avant la lecture [{read_start}, {gpu_end}]")
        }
        Some((ws, we)) if ws <= t_open && gpu_end <= we => {
            format!("lecture [{read_start}, {gpu_end}] incluse dans l'ecriture [{ws}, {we}]")
        }
        Some((ws, we)) => {
            return Ok(format!(
                "ESSAI INVALIDE : ordre non demontre (ecriture [{ws}, {we}], lecture [{read_start}, {gpu_end}])"
            ))
        }
    };
    Ok(format!("mode {mode} : sortie {seen:?} (reference : Frame({number})) ; {order}"))
}

/// `intrude <nom>` : processus etranger qui envoie un bonjour au rendez-vous (doit etre ignore).
pub fn intrude(name: &str) -> Result<(), String> {
    let me = ReceivePort::new()?;
    let meeting = mach::look_up(name)?;
    mach::send(meeting, proto::HELLO, Some((me.0, MACH_MSG_TYPE_MAKE_SEND)), &[], SEND_TIMEOUT_MS)
        .map_err(|kr| format!("{kr:#x}"))?;
    Ok(())
}
