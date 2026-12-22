//! `fils_factice_macos <rôle> <faute> <action> [arguments]` : se confine (ou fait semblant, selon la faute), attend le
//! fichier, puis exécute l'action et écrit un constat par ligne sur sa sortie standard.

use std::ffi::{CString, c_char, c_int};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio, exit};
use std::time::Duration;

use utsushi_process::child_side::{self, EXIT_NOT_CONFINED, FileChannel, NotConfined};
use utsushi_process::{ChildRole, ChildSpec, Launcher};

unsafe extern "C" {
    static bootstrap_port: libc::mach_port_t;
    fn bootstrap_look_up(bp: libc::mach_port_t, name: *const c_char, port: *mut libc::mach_port_t) -> c_int;
}

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, reaper, media] = args.as_slice()
        && mode == "principal"
    {
        principal(reaper, media);
    }
    if let [mode, reaper] = args.as_slice()
        && mode == "principal-sans-sigchld"
    {
        principal_without_sigchld(reaper);
    }
    let [role, fault, action, rest @ ..] = args.as_slice() else { exit(2) };
    let role = match role.as_str() {
        "analyze" => ChildRole::Analyze,
        "decode" => ChildRole::Decode,
        "audio" => ChildRole::Audio,
        "subtitles" => ChildRole::Subtitles,
        _ => exit(2),
    };
    let Ok(channel) = confine(role, fault) else { exit(EXIT_NOT_CONFINED.into()) };
    if let Some(mode) = action.strip_prefix("session-") {
        crate::session::run(role, mode, channel);
    }
    if action == "meurt" {
        exit(0);
    }
    if action == "attend" {
        wait_for_eof(channel);
    }
    if action == "fds" {
        println!("AVANT {:?}", open_fds());
    }
    let Ok(mut file) = channel.take_file() else { exit(8) };
    match action.as_str() {
        "fds" => describe_process(&file),
        "sondes" => probes(&mut file, rest),
        "alloue" => allocate(number(&rest[0]), number(&rest[1])),
        "obstine" => stubborn(),
        "relance" => run_again(),
        _ => exit(2),
    }
}

/// Principal lancé par un programme qui ignore SIGCHLD : écrit le code de sortie de son fils.
fn principal_without_sigchld(reaper: &str) -> ! {
    // SAFETY : même état que celui hérité d'un tel programme.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    let launcher = Launcher::start(Path::new(reaper)).expect("faucheur");
    let args = ["decode", "aucune", "session-part-au-hello"].map(String::from).into();
    let spec = ChildSpec { exe: std::env::current_exe().unwrap(), args, role: ChildRole::Decode };
    let mut child = launcher.spawn(&spec).expect("fils");
    // Fermer son entrée suffit à le faire partir.
    drop(child.take_io());
    let end = child.wait(std::time::Duration::from_secs(5)).expect("faucheur").expect("fin du fils");
    // SAFETY : la valeur rendue est le réglage en place, que le lanceur doit avoir rétabli.
    let restored = unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_DFL;
    println!("{:?} {restored}", end.status.code());
    exit(0)
}

/// Joue le principal de CM7 : lance un fils obstiné, laisse fuir tous ses descripteurs dans un programme sans rapport
/// (qui garde donc le canal du faucheur ouvert), écrit les deux PID, puis attend d'être tué.
fn principal(reaper: &str, media: &str) -> ! {
    // Un shell fait ignorer SIGINT à ses commandes d'arrière-plan : ce principal doit pouvoir en mourir.
    // SAFETY : retour au traitement par défaut.
    unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    let launcher = Launcher::start(Path::new(reaper)).expect("faucheur");
    let args = ["audio", "aucune", "obstine"].map(String::from).into();
    let spec = ChildSpec { exe: std::env::current_exe().unwrap(), args, role: ChildRole::Audio };
    let mut child = launcher.spawn(&spec).expect("fils");
    let (_input, mut output) = child.take_io().unwrap();
    child.send_file(&File::open(media).unwrap()).unwrap();
    output.read_exact(&mut [0; 8]).unwrap();
    for fd in open_fds().into_iter().filter(|&fd| fd > 2) {
        // SAFETY : descripteur ouvert de ce processus de test.
        unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
    }
    let mut unrelated = Command::new("/bin/sleep").arg("30").process_group(0).stdout(Stdio::null()).spawn().unwrap();
    println!("{} {}", child.pid(), unrelated.id());
    let _ = unrelated.wait();
    exit(0)
}

fn number(text: &str) -> usize {
    text.parse().unwrap_or_else(|_| exit(2))
}

fn confine(role: ChildRole, fault: &str) -> Result<FileChannel, NotConfined> {
    let widened = |rule: &str| child_side::profile_text(role) + rule;
    match fault {
        "aucune" => child_side::confine(role),
        "sans-confinement" => child_side::confine_with_fault(None),
        "profil-invalide" => child_side::confine_with_fault(Some("(version 1)(deny default)(allow inconnue)")),
        "profil-analyse" => child_side::confine_with_fault(Some(&child_side::profile_text(ChildRole::Analyze))),
        "profil-et-reseau" => child_side::confine_with_fault(Some(&widened("(allow network-outbound)"))),
        "profil-et-ecriture" => child_side::confine_with_fault(Some(&widened("(allow file-write*)"))),
        "profil-et-dossiers" => {
            child_side::confine_with_fault(Some(&widened("(allow file-read-data (subpath \"/Users\"))")))
        }
        "profil-et-lecture" => child_side::confine_with_fault(Some(&widened("(allow file-read*)"))),
        _ => exit(2),
    }
}

fn open_fds() -> Vec<RawFd> {
    // SAFETY : lecture des drapeaux, sans effet sur un descripteur fermé.
    unsafe { (0..libc::getdtablesize()).filter(|&fd| libc::fcntl(fd, libc::F_GETFD) != -1).collect() }
}

fn describe_process(file: &File) {
    println!("APRES {:?}", open_fds());
    println!("FICHIER {}", file.as_raw_fd());
    let variables: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
    println!("ENVIRONNEMENT {variables:?}");
    for fd in [0, 2] {
        // SAFETY : structure de sortie possédée.
        let kind = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            libc::fstat(fd, &mut stat);
            stat.st_mode & libc::S_IFMT
        };
        println!(
            "FD{fd} {}",
            match kind {
                libc::S_IFCHR => "peripherique",
                libc::S_IFIFO => "tube",
                _ => "autre",
            }
        );
    }
    // SAFETY : tampon d'un octet.
    report("ecriture-erreurs", unsafe { libc::write(2, b"x".as_ptr().cast(), 1) } == 1);
}

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn cstr(text: &str) -> CString {
    CString::new(text).unwrap()
}

/// Écrit `PERMIS`, ou `REFUSE <code>` avec l'erreur du dernier appel.
fn report(name: &str, allowed: bool) {
    let error = errno();
    println!("{name} {}", if allowed { "PERMIS".to_string() } else { format!("REFUSE {error}") });
}

fn try_open(name: &str, path: &str) {
    // SAFETY : chaîne C valide ; le descripteur éventuel disparaît avec ce processus de test.
    report(name, unsafe { libc::open(cstr(path).as_ptr(), libc::O_RDONLY) } >= 0);
}

/// CM4, CM5, CM9. Arguments : chemin du média, dossier personnel, stockage d'un autre fils, port TCP, port UDP, chemin
/// de la socket locale, PID d'un autre fils.
fn probes(file: &mut File, args: &[String]) {
    let [media, home, storage, tcp, udp, unix, sibling] = args else { exit(2) };
    report("lecture-descripteur", file.read(&mut [0; 4]).is_ok_and(|n| n > 0));
    // SAFETY : tampon d'un octet.
    report("ecriture-descripteur", unsafe { libc::write(file.as_raw_fd(), b"x".as_ptr().cast(), 1) } == 1);
    try_open("chemin-du-media", media);
    try_open("dossier-personnel", home);
    try_open("stockage-d-un-autre", storage);

    // SAFETY : adresses initialisées ci-dessous, tailles exactes.
    unsafe {
        let mut inet: libc::sockaddr_in = std::mem::zeroed();
        inet.sin_family = libc::AF_INET as u8;
        inet.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let size = size_of::<libc::sockaddr_in>() as u32;
        inet.sin_port = (number(tcp) as u16).to_be();
        let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        report("tcp", libc::connect(socket, (&raw const inet).cast(), size) == 0);
        inet.sin_port = (number(udp) as u16).to_be();
        let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        report("udp", libc::sendto(socket, b"x".as_ptr().cast(), 1, 0, (&raw const inet).cast(), size) == 1);

        let mut local: libc::sockaddr_un = std::mem::zeroed();
        local.sun_family = libc::AF_UNIX as u8;
        for (to, from) in local.sun_path.iter_mut().zip(unix.bytes()) {
            *to = from as c_char;
        }
        let socket = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        let size = size_of::<libc::sockaddr_un>() as u32;
        report("socket-locale", libc::connect(socket, (&raw const local).cast(), size) == 0);
    }

    report("lancement", Command::new("/usr/bin/true").status().is_ok());
    // SAFETY : l'enfant éventuel s'arrête aussitôt, sans rien exécuter d'autre.
    unsafe {
        let forked = libc::fork();
        if forked == 0 {
            libc::_exit(0);
        }
        report("fork", forked > 0);
        report("signal-a-un-autre", libc::kill(number(sibling) as libc::pid_t, 0) == 0);
        let mut port = 0;
        let service = cstr("com.apple.coreservices.launchservicesd");
        report("service-mach", bootstrap_look_up(bootstrap_port, service.as_ptr(), &mut port) == 0);
    }
}

/// Alloue et touche `mib` Mio sur chacun de `threads` fils d'exécution, en parallèle.
fn allocate(mib: usize, threads: usize) {
    let workers: Vec<_> = (0..threads)
        .map(|_| {
            std::thread::spawn(move || {
                let mut block = vec![0u8; mib << 20];
                block.iter_mut().step_by(4096).for_each(|byte| *byte = 1);
                std::hint::black_box(&block);
                block
            })
        })
        .collect();
    let blocks: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
    println!("ALLOUE {}", blocks.len());
}

/// Ignore tout ce qui pourrait l'arrêter poliment, tubes fermés compris.
fn stubborn() -> ! {
    // SAFETY : simple changement de traitement de signaux.
    unsafe {
        for signal in [libc::SIGHUP, libc::SIGPIPE, libc::SIGTERM, libc::SIGINT] {
            libc::signal(signal, libc::SIG_IGN);
        }
    }
    println!("OBSTINE");
    loop {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Reste vivant sans temporisation jusqu'a la fermeture de l'entree standard (EOF) ou l'arret impose par le principal.
fn wait_for_eof(_channel: FileChannel) -> ! {
    let mut stdin = std::io::stdin().lock();
    let mut buf = [0u8; 16];
    loop {
        match stdin.read(&mut buf) {
            Ok(0) => exit(0),
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => exit(0),
        }
    }
}

/// Tente de se relancer pour perdre son plafond mémoire.
fn run_again() {
    let exe = cstr(std::env::current_exe().unwrap().to_str().unwrap());
    let argv = [exe.as_ptr(), std::ptr::null()];
    // SAFETY : tableaux terminés par un pointeur nul ; `execv` ne revient qu'en cas d'échec.
    unsafe { libc::execv(exe.as_ptr(), argv.as_ptr()) };
    report("relance", false);
}
