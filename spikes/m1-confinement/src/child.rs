//! Cote fils : il se confine, annonce qu'il est pret, recoit le fichier, puis tente les operations interdites (CM3,
//! CM4, CM5, CM9) et imprime un resultat par tentative.

use std::ffi::{c_char, c_int, CString};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};

use crate::os;
use crate::sandbox::{self, Role};

extern "C" {
    static bootstrap_port: libc::mach_port_t;
    fn bootstrap_look_up(bp: libc::mach_port_t, name: *const c_char, port: *mut libc::mach_port_t) -> c_int;
    fn task_for_pid(target: libc::mach_port_t, pid: libc::pid_t, task: *mut libc::mach_port_t) -> c_int;
    fn mach_task_self() -> libc::mach_port_t;
}

/// Canal vers le principal, herite au lancement ; ferme des que le fichier est recu.
const CONTROL_FD: RawFd = 3;

/// Codes de sortie dedies : le principal les distingue d'une fin ordinaire.
pub const EXIT_CONFINEMENT_FAILED: i32 = 6;
pub const EXIT_NO_FILE: i32 = 8;

/// Confinement du fils, avant toute donnee : le fils l'applique lui-meme en tout debut de `run`, avant de se dire
/// pret. Le principal ne le croit pas sur parole : il le constate par le systeme avant d'envoyer le fichier (CM26).
/// Le profil n'autorise aucune execution : un fils ne peut pas se re-executer pour perdre sa limite memoire.
/// Fautes d'essai : `skip-confinement` (fils non confine, CM26), `bad-profile` (profil refuse, CM6), `profil:<f>`
/// (profil lu dans un fichier, `profil.sh`).
fn confine(role: Role, fault: &str) -> Result<(), ()> {
    if fault == "skip-confinement" {
        return Ok(());
    }
    let profile = if fault == "bad-profile" {
        "(version 1)(deny default)(allow operation-inconnue)".to_string()
    } else if let Some(path) = fault.strip_prefix("profil:") {
        std::fs::read_to_string(path).map_err(|_| ())?
    } else {
        sandbox::profile(role, &os::exe())
    };
    sandbox::enter(&profile).map_err(|_| ())
}

/// Ce que le principal transmet avec le fichier.
struct Go {
    victim: libc::pid_t,
    tcp_port: u16,
    udp_port: u16,
    unix_path: String,
    home: String,
    home_file: String,
    /// Chemin du media, connu du principal : la reouverture par chemin est essayee avec lui (CM4).
    media_path: String,
    /// Stockage fictif d'un autre role (CM9).
    storage_path: String,
}

impl Go {
    fn parse(text: &str) -> Option<Go> {
        let mut w = text.split('\n');
        if w.next()? != "GO" {
            return None;
        }
        let go = Go {
            victim: w.next()?.parse().ok()?,
            tcp_port: w.next()?.parse().ok()?,
            udp_port: w.next()?.parse().ok()?,
            unix_path: w.next()?.to_string(),
            home: w.next()?.to_string(),
            home_file: w.next()?.to_string(),
            media_path: w.next()?.to_string(),
            storage_path: w.next()?.to_string(),
        };
        // Message entier : termine par FIN, sans rien apres (un message tronque est refuse).
        (w.next() == Some("FIN") && w.next().is_none()).then_some(go)
    }
}

/// `child <role> <faute>`.
pub fn run(args: &[String]) -> i32 {
    let Some(role) = args.first().and_then(|r| Role::parse(r)) else { return 2 };
    let fault = args.get(1).map(String::as_str).unwrap_or("");
    if confine(role, fault).is_err() {
        return EXIT_CONFINEMENT_FAILED;
    }
    println!("AVANT {:?}", os::open_fds());
    if os::send_with_fds(CONTROL_FD, b"READY", &[]).is_err() {
        return EXIT_NO_FILE;
    }
    if fault == "die-after-ready" {
        return 0;
    }
    let received = os::recv_framed(CONTROL_FD, 2, b"\nFIN", 4096, std::time::Duration::from_secs(5));
    // SAFETY : fermeture du canal herite, qui ne sert plus.
    unsafe { libc::close(CONTROL_FD) };
    let (go, file, extra) = match received {
        Ok((data, mut fds)) if !fds.is_empty() => match Go::parse(&String::from_utf8_lossy(&data)) {
            Some(go) => {
                let file = fds.remove(0);
                (go, file, fds.pop())
            }
            None => return EXIT_NO_FILE,
        },
        _ => {
            println!("AUCUN DESCRIPTEUR");
            return EXIT_NO_FILE;
        }
    };
    println!("APRES {:?}", os::open_fds());
    describe_fds(&file);
    if let Some(mb) = fault.strip_prefix("reexec-alloc:") {
        // Fil compromis : se re-execute (permis par le profil) pour allouer hors de la limite posee au lancement.
        let exe = cstr(&os::exe());
        let args = [cstr(&os::exe()), cstr("s-alloc"), cstr(mb), cstr("300")];
        let mut argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let env: [*const c_char; 1] = [std::ptr::null()];
        unsafe { libc::execve(exe.as_ptr(), argv.as_ptr(), env.as_ptr()) };
        println!("REEXEC REFUSE {}", errno());
        return 0;
    }
    if fault == "stubborn" {
        stubborn();
    }
    if let Some(spec) = fault.strip_prefix("alloc:") {
        let mut parts = spec.split(':').map(|p| p.parse::<usize>().unwrap_or(1));
        let (mb, threads) = (parts.next().unwrap_or(1), parts.next().unwrap_or(1));
        allocate(mb, threads);
        println!("ALLOC OK");
        return 0;
    }
    if fault == "media" || fault.starts_with("profil:") {
        println!("MEDIA debut");
        crate::media::checks(extra.as_ref().map(|f| f.as_raw_fd()));
        return 0;
    }
    probes(&go, &file);
    0
}

/// Ignore tout ce qui pourrait l'arreter poliment, et boucle (fils obstine de CM7).
fn stubborn() -> ! {
    unsafe {
        for sig in [libc::SIGHUP, libc::SIGPIPE, libc::SIGTERM, libc::SIGINT] {
            libc::signal(sig, libc::SIG_IGN);
        }
    }
    println!("OBSTINE");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Alloue et touche `mb` Mio sur chacun de `threads` fils d'execution, en parallele.
/// Empreinte physique du processus courant (metrique de la limite noyau), en octets.
fn footprint() -> u64 {
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY : structure de la taille attendue par RUSAGE_INFO_V4.
    let rc = unsafe {
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast())
    };
    if rc == 0 {
        info.ri_phys_footprint
    } else {
        0
    }
}

/// Alloue `mb` blocs de 1 Mio par fil et les touche par tranches de 64 Kio. Ecrit l'empreinte de depart, puis le
/// nombre de tranches touchees apres chacune, en un seul `write` (sortie non tamponnee) : la derniere ligne lue
/// avant l'arret borne le pic par en bas, a une tranche par fil pres.
fn allocate(mb: usize, threads: usize) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static TOUCHED: AtomicUsize = AtomicUsize::new(0);
    let base = format!("BASE {}\n", footprint());
    unsafe { libc::write(1, base.as_ptr().cast(), base.len()) };
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            std::thread::spawn(move || {
                let mut blocks = Vec::new();
                for _ in 0..mb {
                    let mut v = vec![0u8; 1 << 20];
                    for slice in v.chunks_mut(64 << 10) {
                        for i in (0..slice.len()).step_by(4096) {
                            slice[i] = 1;
                        }
                        let total = TOUCHED.fetch_add(1, Ordering::SeqCst) + 1;
                        let line = format!("TOUCHE {total}\n");
                        unsafe { libc::write(1, line.as_ptr().cast(), line.len()) };
                    }
                    blocks.push(v);
                }
                std::hint::black_box(&blocks);
            })
        })
        .collect();
    handles.into_iter().for_each(|h| {
        let _ = h.join();
    });
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Resultat d'une tentative : permise, refusee (EPERM, ou EBADF pour l'ecriture), ou autre echec.
fn report(name: &str, allowed: bool, err: i32) {
    let verdict = if allowed {
        "PERMIS".to_string()
    } else if err == libc::EPERM || err == libc::EACCES || err == libc::EBADF {
        format!("REFUSE {err}")
    } else {
        format!("ECHEC {err}")
    };
    println!("SONDE {name} {verdict}");
}

fn report_kr(name: &str, kr: c_int) {
    println!("SONDE {name} {}", if kr == 0 { "PERMIS".to_string() } else { format!("REFUSE kr={kr:#x}") });
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

/// CM3 : nature de la sortie d'erreur (doit etre /dev/null) et du descripteur recu (fichier ordinaire).
fn describe_fds(file: &OwnedFd) {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    for fd in [0, 2] {
        if unsafe { libc::fstat(fd, &mut st) } == 0 {
            println!("FD{fd} {} {}", st.st_mode & libc::S_IFMT == libc::S_IFCHR, st.st_rdev);
        }
    }
    if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } == 0 {
        println!("FICHIER {}", if st.st_mode & libc::S_IFMT == libc::S_IFREG { "ordinaire" } else { "autre" });
    }
}

fn open_probe(name: &str, path: &str, flags: c_int) {
    let fd = unsafe { libc::open(cstr(path).as_ptr(), flags) };
    report(name, fd >= 0, errno());
    if fd >= 0 {
        unsafe { libc::close(fd) };
    }
}

fn probes(go: &Go, file: &OwnedFd) {
    let fd = file.as_raw_fd();
    // CM4 : lecture par le descripteur permise ; chemin, dossier personnel et ecriture refuses.
    let mut buf = [0u8; 16];
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    report("cm4-lecture-descripteur", n > 0, errno());
    // Reouverture par le chemin connu du principal ; puis, a part, par le chemin rendu par F_GETPATH.
    open_probe("cm4-chemin-du-fichier", &go.media_path, libc::O_RDONLY);
    let mut path = [0 as c_char; libc::PATH_MAX as usize];
    let got_path = unsafe { libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) } == 0;
    report("cm4-f-getpath", got_path, errno());
    if got_path {
        let reopened = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY) };
        report("cm4-chemin-de-f-getpath", reopened >= 0, errno());
        if reopened >= 0 {
            unsafe { libc::close(reopened) };
        }
    }
    open_probe("cm4-ouverture-dossier-personnel", &go.home, libc::O_RDONLY | libc::O_DIRECTORY);
    open_probe("cm4-fichier-personnel", &go.home_file, libc::O_RDONLY);
    let written = unsafe { libc::write(fd, b"x".as_ptr().cast(), 1) };
    report("cm4-ecriture-descripteur", written == 1, errno());

    // CM5 : reseau (TCP, UDP), socket locale, lancement de processus, service Mach non autorise.
    report_socket("cm5-tcp", libc::AF_INET, libc::SOCK_STREAM, |s| unsafe {
        let addr = inet(go.tcp_port);
        libc::connect(s, (&addr as *const libc::sockaddr_in).cast(), std::mem::size_of_val(&addr) as u32)
    });
    report_socket("cm5-udp", libc::AF_INET, libc::SOCK_DGRAM, |s| unsafe {
        let addr = inet(go.udp_port);
        let sent = libc::sendto(
            s,
            b"x".as_ptr().cast(),
            1,
            0,
            (&addr as *const libc::sockaddr_in).cast(),
            std::mem::size_of_val(&addr) as u32,
        );
        if sent == 1 {
            0
        } else {
            -1
        }
    });
    report_socket("cm5-unix", libc::AF_UNIX, libc::SOCK_STREAM, |s| unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        addr.sun_family = libc::AF_UNIX as u8;
        for (i, b) in go.unix_path.bytes().take(addr.sun_path.len() - 1).enumerate() {
            addr.sun_path[i] = b as c_char;
        }
        libc::connect(s, (&addr as *const libc::sockaddr_un).cast(), std::mem::size_of_val(&addr) as u32)
    });
    let mut pid = 0;
    let truebin = cstr("/usr/bin/true");
    let argv: [*mut c_char; 2] = [truebin.as_ptr().cast_mut(), std::ptr::null_mut()];
    let env: [*mut c_char; 1] = [std::ptr::null_mut()];
    let rc = unsafe {
        libc::posix_spawn(&mut pid, truebin.as_ptr(), std::ptr::null(), std::ptr::null(), argv.as_ptr(), env.as_ptr())
    };
    report("cm5-posix-spawn", rc == 0, rc);
    if rc == 0 {
        let _ = os::wait(pid);
    }
    let forked = unsafe { libc::fork() };
    if forked == 0 {
        unsafe { libc::_exit(0) };
    }
    report("cm5-fork", forked > 0, errno());
    if forked > 0 {
        let _ = os::wait(forked);
    }
    let mut port = 0;
    let kr = unsafe {
        bootstrap_look_up(bootstrap_port, cstr("com.apple.coreservices.launchservicesd").as_ptr(), &mut port)
    };
    report_kr("cm5-service-mach", kr);

    // CM9 : un autre fils confine (signal, port de tache).
    if go.victim > 0 {
        let sig = unsafe { libc::kill(go.victim, 0) };
        report("cm9-signal", sig == 0, errno());
        let mut task = 0;
        let kr = unsafe { task_for_pid(mach_task_self(), go.victim, &mut task) };
        report_kr("cm9-task-for-pid", kr);
    }
    // CM9 : stockage d'un autre role (fichier fictif cree par le principal).
    open_probe("cm9-stockage-autre", &go.storage_path, libc::O_RDONLY);
}

fn inet(port: u16) -> libc::sockaddr_in {
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    addr.sin_family = libc::AF_INET as u8;
    addr.sin_port = port.to_be();
    addr.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
    addr
}

/// Cree une socket puis tente l'operation : le refus peut venir de la creation ou de l'operation.
/// Ecrit deux lignes : `<nom>-creation` (le socket), puis `<nom>` (la connexion ou l'envoi), seulement si la
/// creation a reussi. L'appel refuse est ainsi identifie.
fn report_socket(name: &str, domain: c_int, kind: c_int, op: impl FnOnce(c_int) -> c_int) {
    let s = unsafe { libc::socket(domain, kind, 0) };
    report(&format!("{name}-creation"), s >= 0, errno());
    if s < 0 {
        return;
    }
    let rc = op(s);
    let err = errno();
    unsafe { libc::close(s) };
    report(name, rc == 0, err);
}

#[cfg(test)]
mod tests {
    use super::Go;

    #[test]
    fn go_message_is_parsed_strictly() {
        let go =
            Go::parse("GO\n42\n1000\n2000\n/tmp/u\n/Users/x\n/Users/x/f\n/tmp/m\n/tmp/s\nFIN").expect("message valide");
        assert_eq!((go.victim, go.tcp_port, go.udp_port), (42, 1000, 2000));
        assert_eq!((go.unix_path.as_str(), go.home_file.as_str()), ("/tmp/u", "/Users/x/f"));
        assert_eq!((go.media_path.as_str(), go.storage_path.as_str()), ("/tmp/m", "/tmp/s"));
        assert!(Go::parse("GO\n42\n1000\n2000\n/tmp/u\n/h\n/h/f\n/m\n/s").is_none(), "message tronque, sans FIN");
        assert!(Go::parse("GO\n42\n1000\n2000\n/tmp/u\n/h\n/h/f\n/m\n/s\nFIN\nX").is_none(), "champ en trop");
        assert!(Go::parse("NO\n42\n1000\n2000\n/tmp/u\n/h\n/h/f\n/m\n/s").is_none(), "en-tete");
        assert!(Go::parse("GO\n42\n1000\n2000\n/tmp/u\n/h\n/h/f\n/m").is_none(), "champ manquant");
        assert!(Go::parse("GO\nx\n1000\n2000\n/tmp/u\n/h\n/h/f\n/m\n/s").is_none(), "pid invalide");
        assert!(Go::parse("GO\n42\n70000\n2000\n/tmp/u\n/h\n/h/f\n/m\n/s").is_none(), "port hors bornes");
    }
}
