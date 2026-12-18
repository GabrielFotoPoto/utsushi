//! Sondes brutes de la premiere etape (faisabilite), gardees comme preuve : `sonde <nom>`.
//! Chaque sonde repond a une question du cadrage (`docs/LOT-MACOS.md`, M.1) et imprime un resultat brut.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;
use std::time::{Duration, Instant};

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    /// SPI exportee par libsystem_sandbox (absente des en-tetes publics) : avec une operation nulle et le filtre 0,
    /// rend 1 si le processus `pid` est confine.
    fn sandbox_check(pid: libc::pid_t, operation: *const c_char, filter: c_int, ...) -> c_int;
    fn task_for_pid(target: libc::mach_port_t, pid: libc::pid_t, task: *mut libc::mach_port_t) -> c_int;
    fn mach_task_self() -> libc::mach_port_t;
}

/// Profil de test : refus par defaut, rien d'autre que ce qu'exige le lancement d'un binaire.
const PROFILE: &str = "(version 1)(deny default)(allow file-read-metadata)(allow file-read-data (subpath \"/usr/lib\") (subpath \"/System/Library\"))";

fn confine() -> Result<(), String> {
    let profile = CString::new(PROFILE).unwrap();
    let mut err: *mut c_char = ptr::null_mut();
    // SAFETY : profil valide, tampon d'erreur fourni par sandbox_init.
    if unsafe { sandbox_init(profile.as_ptr(), 0, &mut err) } != 0 {
        let msg =
            if err.is_null() { "?".into() } else { unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned() };
        return Err(format!("sandbox_init : {msg}"));
    }
    Ok(())
}

fn is_sandboxed(pid: libc::pid_t) -> c_int {
    // SAFETY : SPI variadique, appelee sans argument de filtre.
    unsafe { sandbox_check(pid, ptr::null(), 0) }
}

fn exe() -> String {
    std::env::current_exe().unwrap().to_string_lossy().into_owned()
}

/// Lance ce meme binaire avec `args` ; rend le PID.
fn spawn(args: &[&str], attr: Option<*mut libc::posix_spawnattr_t>) -> libc::pid_t {
    let path = CString::new(exe()).unwrap();
    let owned: Vec<CString> =
        std::iter::once(exe().as_str()).chain(args.iter().copied()).map(|a| CString::new(a).unwrap()).collect();
    let mut argv: Vec<*mut c_char> = owned.iter().map(|a| a.as_ptr().cast_mut()).collect();
    argv.push(ptr::null_mut());
    let env: [*mut c_char; 1] = [ptr::null_mut()];
    let mut pid = 0;
    // SAFETY : argv et env termines par NULL.
    let rc = unsafe {
        libc::posix_spawn(
            &mut pid,
            path.as_ptr(),
            ptr::null(),
            attr.map_or(ptr::null(), |a| a.cast_const()),
            argv.as_ptr(),
            env.as_ptr(),
        )
    };
    assert_eq!(rc, 0, "posix_spawn");
    pid
}

fn wait(pid: libc::pid_t) -> c_int {
    let mut status = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    status
}

fn describe(status: c_int) -> String {
    if libc::WIFEXITED(status) {
        format!("sortie {}", libc::WEXITSTATUS(status))
    } else if libc::WIFSIGNALED(status) {
        format!("signal {}", libc::WTERMSIG(status))
    } else {
        format!("statut {status:#x}")
    }
}

/// Q1 (CM26) : le principal peut-il constater lui-meme qu'un fils est confine ?
fn probe_check() {
    println!("principal (non confine) : sandbox_check = {}", is_sandboxed(unsafe { libc::getpid() }));
    for mode in ["confine", "lie"] {
        let pid = spawn(&["s-sleep", mode], None);
        std::thread::sleep(Duration::from_millis(300));
        println!("fils {mode:8} : sandbox_check(pid) = {}", is_sandboxed(pid));
        unsafe { libc::kill(pid, libc::SIGKILL) };
        wait(pid);
    }
}

/// Q2 (CM8a) : setrlimit borne-t-il la memoire sur macOS ?
fn probe_rlimit() {
    for which in ["data", "as"] {
        let pid = spawn(&["s-rlimit", which], None);
        println!("RLIMIT_{} a 32 Mio, 96 Mio touches : {}", which.to_uppercase(), describe(wait(pid)));
    }
}

/// Q3 (CM8b) : empreinte et maximum de vie lus par le principal.
fn probe_footprint() {
    let pid = spawn(&["s-alloc", "96", "1500"], None);
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < Duration::from_millis(1200) {
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast())
        };
        if rc == 0 {
            seen.push((
                start.elapsed().as_millis(),
                info.ri_phys_footprint >> 20,
                info.ri_lifetime_max_phys_footprint >> 20,
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for (t, now, max) in seen {
        println!("t={t:5} ms  empreinte {now:4} Mio  maximum de vie {max:4} Mio");
    }
    wait(pid);
}

/// Q4 (CM8a) : limite memoire appliquee par le noyau a la creation (SPI posix_spawnattr_setjetsam_ext).
fn probe_jetsam() {
    type SetJetsamExt = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, i16, c_int, c_int, c_int) -> c_int;
    let name = CString::new("posix_spawnattr_setjetsam_ext").unwrap();
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if sym.is_null() {
        println!("posix_spawnattr_setjetsam_ext absente");
        return;
    }
    let set: SetJetsamExt = unsafe { std::mem::transmute::<*mut c_void, SetJetsamExt>(sym) };
    let mut attr: libc::posix_spawnattr_t = ptr::null_mut();
    unsafe { libc::posix_spawnattr_init(&mut attr) };
    // Drapeaux : POSIX_SPAWN_JETSAM_MEMLIMIT_ACTIVE_FATAL (0x04) | INACTIVE_FATAL (0x08) ; priorite -1 = inchangee.
    let rc = unsafe { set(&mut attr, 0x04 | 0x08, -1, 32, 32) };
    println!("setjetsam_ext(32 Mio, fatal) : {rc}");
    for mb in ["8", "24", "40", "96"] {
        let start = Instant::now();
        let pid = spawn(&["s-alloc", mb, "300"], Some(&mut attr));
        let status = wait(pid);
        println!(
            "fils qui touche {mb:>2} Mio sous limite 32 Mio : {} apres {} ms",
            describe(status),
            start.elapsed().as_millis()
        );
    }
    let pid = spawn(&["s-threads", "8", "16"], Some(&mut attr));
    println!("8 fils d'execution qui touchent 16 Mio chacun en parallele : {}", describe(wait(pid)));
    unsafe { libc::posix_spawnattr_destroy(&mut attr) };
}

/// Q5 (CM9) : un fils confine peut-il signaler ou ouvrir la tache d'un autre fils ?
fn probe_lateral() {
    let victim = spawn(&["s-sleep", "confine"], None);
    std::thread::sleep(Duration::from_millis(300));
    let pid = victim.to_string();
    let attacker = spawn(&["s-attack", &pid, "confine"], None);
    println!("attaquant confine : {}", describe(wait(attacker)));
    let control = spawn(&["s-attack", &pid, "lie"], None);
    println!("attaquant non confine (temoin) : {}", describe(wait(control)));
    unsafe { libc::kill(victim, libc::SIGKILL) };
    println!("victime : {}", describe(wait(victim)));
}

/// Q6 (CM7) : un fils qui ignore tout survit-il a la mort brutale du principal ? Puis avec un faucheur : un
/// processus de confiance, parent du fils, qui surveille le principal (kqueue NOTE_EXIT) et tue le fils.
fn probe_orphan() {
    orphan_case("s-parent", "sans faucheur");
    orphan_case("s-parent-reaper", "avec faucheur");
}

/// Instant de demarrage d'un processus : avec le PID, il l'identifie (un PID reutilise a un autre instant).
fn start_time(pid: libc::pid_t) -> Option<(u64, u64)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY : structure de la taille annoncee.
    let n = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size)
    };
    (n == size && info.pbi_status != libc::SZOMB).then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// Fichier propre a ce lancement : PID et instant de demarrage du fils obstine.
fn write_identity(path: &str, pid: libc::pid_t) {
    let (sec, usec) = start_time(pid).unwrap_or((0, 0));
    std::fs::write(path, format!("{pid} {sec} {usec}")).unwrap();
}

fn orphan_case(mode: &str, label: &str) {
    let path = format!("{}/utsushi-m1-orphan-{}-{mode}.pid", std::env::temp_dir().display(), std::process::id());
    let _ = std::fs::remove_file(&path);
    let parent = spawn(&[mode, &path], None);
    std::thread::sleep(Duration::from_millis(400));
    let text = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let mut words = text.split_whitespace().map(|w| w.parse::<u64>().unwrap());
    let (child, start) = (words.next().unwrap() as libc::pid_t, (words.next().unwrap(), words.next().unwrap()));
    unsafe { libc::kill(parent, libc::SIGKILL) };
    wait(parent);
    std::thread::sleep(Duration::from_millis(2000));
    // Vivant et toujours le meme processus (meme instant de demarrage) : sinon, rien a signaler ni a tuer.
    let alive = start_time(child) == Some(start);
    println!("{label} : principal tue (SIGKILL) ; fils obstine vivant 2 s apres : {alive}");
    if alive {
        unsafe { libc::kill(child, libc::SIGKILL) };
    }
}

fn child_main(args: &[String]) -> c_int {
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    let confine_if = |m: &str| {
        if m == "confine" {
            confine().map_err(|e| eprintln!("{e}")).ok();
        }
    };
    match args[0].as_str() {
        "s-sleep" => {
            confine_if(mode);
            std::thread::sleep(Duration::from_secs(30));
            0
        }
        "s-rlimit" => {
            let res = if mode == "data" { libc::RLIMIT_DATA } else { libc::RLIMIT_AS };
            let lim = libc::rlimit { rlim_cur: 32 << 20, rlim_max: 32 << 20 };
            if unsafe { libc::setrlimit(res, &lim) } != 0 {
                let mut cur = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                unsafe { libc::getrlimit(res, &mut cur) };
                eprintln!(
                    "setrlimit refuse : {} (actuel {:#x} / {:#x})",
                    std::io::Error::last_os_error(),
                    cur.rlim_cur,
                    cur.rlim_max
                );
                return 3;
            }
            touch(96);
            0
        }
        "s-alloc" => {
            let mb: usize = mode.parse().unwrap();
            touch(mb);
            std::thread::sleep(Duration::from_millis(args[2].parse().unwrap()));
            0
        }
        "s-threads" => {
            let n: usize = mode.parse().unwrap();
            let mb: usize = args[2].parse().unwrap();
            let handles: Vec<_> = (0..n).map(|_| std::thread::spawn(move || touch(mb))).collect();
            handles.into_iter().for_each(|h| h.join().unwrap());
            0
        }
        "s-attack" => {
            let victim: libc::pid_t = args[1].parse().unwrap();
            confine_if(args.get(2).map(String::as_str).unwrap_or(""));
            let mut task = 0;
            let tfp = unsafe { task_for_pid(mach_task_self(), victim, &mut task) };
            let sig = unsafe { libc::kill(victim, 0) };
            let errno = std::io::Error::last_os_error();
            println!("  task_for_pid : {tfp:#x} ; kill(victime, 0) : {sig} ({errno})");
            if tfp == 0 || sig == 0 {
                1
            } else {
                0
            }
        }
        "s-parent" => {
            let child = spawn(&["s-stubborn"], None);
            write_identity(mode, child);
            std::thread::sleep(Duration::from_secs(30));
            0
        }
        "s-parent-reaper" => {
            spawn(&["s-reaper", mode], None);
            std::thread::sleep(Duration::from_secs(30));
            0
        }
        "s-reaper" => {
            let watched = unsafe { libc::getppid() };
            let child = spawn(&["s-stubborn", "confine"], None);
            write_identity(mode, child);
            let start = Instant::now();
            wait_exit(watched);
            unsafe { libc::kill(child, libc::SIGKILL) };
            wait(child);
            eprintln!("faucheur : fils tue {} ms apres la fin du principal", start.elapsed().as_millis());
            0
        }
        "s-stubborn" => {
            confine_if(mode);
            unsafe {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                libc::signal(libc::SIGPIPE, libc::SIG_IGN);
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            loop {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        _ => 2,
    }
}

/// Attend la fin du processus `pid` (qui n'est pas notre fils) ; rend aussitot s'il n'existe deja plus.
fn wait_exit(pid: libc::pid_t) {
    unsafe {
        let kq = libc::kqueue();
        let change = libc::kevent {
            ident: pid as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: ptr::null_mut(),
        };
        let mut event: libc::kevent = std::mem::zeroed();
        // Si le principal est deja mort (ESRCH), kevent echoue aussitot : on tue sans attendre.
        libc::kevent(kq, &change, 1, &mut event, 1, ptr::null());
        libc::close(kq);
    }
}

/// Alloue et touche `mb` Mio (chaque page ecrite).
fn touch(mb: usize) {
    let mut blocks = Vec::new();
    for _ in 0..mb {
        let mut v = vec![0u8; 1 << 20];
        for i in (0..v.len()).step_by(4096) {
            v[i] = 1;
        }
        blocks.push(v);
    }
    std::hint::black_box(&blocks);
}

/// `sonde <nom>` : sondes brutes de la premiere etape.
pub fn run(name: &str) -> i32 {
    match name {
        "check" => probe_check(),
        "rlimit" => probe_rlimit(),
        "footprint" => probe_footprint(),
        "jetsam" => probe_jetsam(),
        "lateral" => probe_lateral(),
        "orphan" => probe_orphan(),
        _ => {
            eprintln!("sondes : check | rlimit | footprint | jetsam | lateral | orphan");
            return 2;
        }
    }
    0
}

/// Processus auxiliaires des sondes (`s-...`) ; `None` si `args[0]` n'en est pas un.
pub fn child(args: &[String]) -> Option<i32> {
    args.first().filter(|a| a.starts_with("s-")).map(|_| child_main(args))
}
