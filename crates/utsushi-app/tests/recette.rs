//! Sous-lot 1.10, recette du lot 1 : C1 (lecture de 10 s), C18 (aucun socket dans les trois processus, puis dans le fils du son : issue #10) et C30
//! (consommation), sur le vrai `utsushi.exe` et ses vrais fils, avec des vidéos de synthèse.
//!
//! - Le vrai exécutable est lancé avec `%LOCALAPPDATA%` redirigé vers un dossier temporaire et
//!   `UTSUSHI_TEST_PIPE_TAG` posé : un test ne rejoint jamais un lecteur de l'utilisateur. Sa fenêtre est fermée par un
//!   `WM_CLOSE` posté sur **sa** fenêtre, jamais par une entrée globale.
//! - Les tests `#[ignore]` affichent de vraies fenêtres et exigent un GPU et les fils construits : `scripts/verify.ps1`
//!   les lance **en release** (C30 est une mesure : le profil de debug la fausse) et un à la fois (ils se mesurent
//!   entre eux). Les autres (analyse des tables de sockets, contrôle négatif, seuils) tournent en CI.
//! - Ce que le test ne voit pas : le nombre d'images affichées par le vrai exécutable (le moteur n'en expose pas le
//!   compte ; il est vérifié plus bas par `utsushi-media` et `utsushi-render`) et la première image vidéo depuis le
//!   lancement (mesurée en deux parties : fenêtre depuis le lancement, première image depuis l'ouverture du moteur).
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use commun::{Harness, Scratch, WAIT, failure_kind, is_failed, is_started, positions};
use utsushi_app::audio::{AUDIO_RING_CAPACITY_BYTES, audio_child_spec};
use utsushi_app::engine::Event;
use utsushi_audio::PcmRingReader;
use utsushi_ipc::{Message, Peer};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{ChildSpec, Event as ChildEvent, Failure, Policies, Supervisor, Timeouts};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

const GPU: &str = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)";

/// C1 : H.264 1080p60 de 10 s.
const TEN_SECONDS: Spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 600);
/// C30 : H.264 1080p60 un peu plus long que les 20 s mesurées (démarrage compris).
const LONG_PLAY: Spec = Spec::new(VideoCodec::H264, 1920, 1080, 60, 1500);

const MAIN_EXE: &str = "utsushi.exe";
const DECODE_EXE: &str = "utsushi-decode.exe";
const ANALYZE_EXE: &str = "utsushi-analyze-child.exe";
const AUDIO_EXE: &str = "utsushi-audio.exe";

/// Seuils de C30 (`docs/LOT-1.md`, « Consommation (#30) »), d'après la mesure S4 (machine partagée).
const CPU_PLAYBACK_MAX_PCT: f64 = 12.0;
const CPU_IDLE_MAX_PCT: f64 = 1.0;
const RESIDENT_MAX_MB: f64 = 180.0;
const WINDOW_MAX_MS: f64 = 300.0;
const FIRST_VIDEO_MAX_MS: f64 = 800.0;

// --- Processus, sockets, consommation ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Proc {
    pid: u32,
    parent: u32,
    exe: String,
    /// Date de création (FILETIME, unités de 100 ns) ; `None` si elle est illisible (accès refusé).
    created: Option<u64>,
}

fn processes() -> Vec<Proc> {
    let mut all = Vec::new();
    // SAFETY : instantané système, entrée de taille déclarée, poignée refermée.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return all };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            all.push(Proc {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase(),
                created: creation_time(entry.th32ProcessID),
            });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    all
}

/// Date de création d'un processus (FILETIME, unités de 100 ns) ; `None` si elle est illisible (accès refusé).
fn creation_time(pid: u32) -> Option<u64> {
    let handle = open_for_query(pid)?;
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY : poignée valide, structures locales.
    let result = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    // SAFETY : poignée ouverte ci-dessus.
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Le processus `root` et tous ses descendants (le principal et ses deux fils), d'après une liste déjà lue.
fn tree_of(all: &[Proc], root: u32) -> Vec<Proc> {
    let top = all.iter().find(|p| p.pid == root).cloned();
    // `root` peut avoir quitté l'instantané (le principal est mort) : on cherche alors ses fils présumés avec une date
    // inconnue, comme pour une date illisible, pour ne jamais cacher un socket (C18).
    let mut found: Vec<Proc> = top.iter().cloned().collect();
    let mut frontier = vec![top.unwrap_or(Proc { pid: root, parent: 0, exe: String::new(), created: None })];
    while let Some(parent) = frontier.pop() {
        for child in all.iter().filter(|p| p.parent == parent.pid && p.pid != root) {
            if found.iter().any(|p| p.pid == child.pid) {
                continue;
            }
            // Un processus créé avant son parent présumé n'est pas son fils : Windows réutilise les PID. Une date
            // illisible ne prouve rien, donc le processus est gardé (C18 ne doit jamais cacher un socket).
            let born_after_parent = match (child.created, parent.created) {
                (Some(child_at), Some(parent_at)) => child_at >= parent_at,
                _ => true,
            };
            if born_after_parent {
                found.push(child.clone());
                frontier.push(child.clone());
            }
        }
    }
    found
}

/// L'arbre de `root` lu sur le système.
fn tree(root: u32) -> Vec<Proc> {
    tree_of(&processes(), root)
}

/// Une ligne d'une table de sockets : propriétaire et description sans adresse (le port suffit à se repérer).
#[derive(Debug, PartialEq, Eq)]
struct SocketRow {
    pid: u32,
    what: String,
}

/// Lit une table `MIB_*TABLE_OWNER_PID` : un compte de 32 bits, puis des lignes de `row_len` octets dont le
/// propriétaire est à `pid_offset` et le port local (ordre réseau, 32 bits) à `port_offset`.
fn parse_owner_table(
    buffer: &[u8],
    row_len: usize,
    port_offset: usize,
    pid_offset: usize,
    kind: &str,
) -> Vec<SocketRow> {
    let u32_at = |at: usize| buffer.get(at..at + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
    let count = u32_at(0).unwrap_or(0) as usize;
    (0..count)
        .filter_map(|n| {
            let row = 4 + n * row_len;
            let pid = u32_at(row + pid_offset)?;
            let port = u16::from_be((u32_at(row + port_offset)? & 0xffff) as u16);
            Some(SocketRow { pid, what: format!("{kind} port local {port}") })
        })
        .collect()
}

fn read_table(mut call: impl FnMut(Option<*mut core::ffi::c_void>, &mut u32) -> u32) -> Vec<u8> {
    let mut size = 0u32;
    // La table des sockets bouge pendant la mesure : on laisse une marge, bornée, avec une courte attente.
    for _ in 0..50 {
        let mut buffer = vec![0u8; size as usize];
        let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast());
        match call(pointer, &mut size) {
            0 => return buffer,
            // ERROR_INSUFFICIENT_BUFFER : la table a grandi entre les deux appels.
            122 => std::thread::sleep(Duration::from_millis(2)),
            other => panic!("table de sockets illisible (code {other})"),
        }
    }
    panic!("table de sockets instable après 50 essais");
}

/// Tous les sockets TCP (IPv4 et IPv6, tous états) et UDP du poste, avec leur processus propriétaire.
fn all_sockets() -> Vec<SocketRow> {
    let tcp = |family: u32| {
        // SAFETY : la table est écrite dans un tampon de la taille annoncée, que `read_table` agrandit au besoin.
        read_table(|buffer, size| unsafe {
            GetExtendedTcpTable(buffer, size, false, family, TCP_TABLE_OWNER_PID_ALL, 0)
        })
    };
    let udp = |family: u32| {
        // SAFETY : idem.
        read_table(|buffer, size| unsafe { GetExtendedUdpTable(buffer, size, false, family, UDP_TABLE_OWNER_PID, 0) })
    };
    let (v4, v6) = (u32::from(AF_INET.0), u32::from(AF_INET6.0));
    let mut rows = parse_owner_table(&tcp(v4), 24, 8, 20, "TCP IPv4");
    rows.extend(parse_owner_table(&tcp(v6), 56, 20, 52, "TCP IPv6"));
    rows.extend(parse_owner_table(&udp(v4), 12, 4, 8, "UDP IPv4"));
    rows.extend(parse_owner_table(&udp(v6), 28, 20, 24, "UDP IPv6"));
    rows
}

fn sockets_of(pids: &[u32]) -> Vec<SocketRow> {
    all_sockets().into_iter().filter(|row| pids.contains(&row.pid)).collect()
}

fn open_for_query(pid: u32) -> Option<windows::Win32::Foundation::HANDLE> {
    // SAFETY : ouverture en lecture seule d'un processus ; la poignée est refermée par l'appelant.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok() }
}

/// Temps processeur cumulé (noyau + utilisateur), en secondes.
fn cpu_seconds(pid: u32) -> Option<f64> {
    let handle = open_for_query(pid)?;
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY : poignée valide, structures locales.
    let result = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    // SAFETY : poignée ouverte ci-dessus.
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) as f64;
    Some((ticks(kernel) + ticks(user)) / 1e7)
}

/// Mémoire résidente (jeu de travail), en Mo.
fn resident_mb(pid: u32) -> Option<f64> {
    let handle = open_for_query(pid)?;
    let mut counters =
        PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : poignée valide, structure locale de la taille déclarée.
    let result = unsafe { GetProcessMemoryInfo(handle, &mut counters, counters.cb) };
    // SAFETY : poignée ouverte ci-dessus.
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;
    Some(counters.WorkingSetSize as f64 / 1_048_576.0)
}

/// Cumule le temps processeur de l'arbre d'un processus, en gardant la dernière valeur vue de chaque processus
/// (un fils qui sort entre deux mesures garde sa part).
#[derive(Default)]
struct CpuMeter {
    seen: BTreeMap<u32, f64>,
}

impl CpuMeter {
    fn sample(&mut self, root: u32) {
        for process in tree(root) {
            if let Some(cpu) = cpu_seconds(process.pid) {
                let slot = self.seen.entry(process.pid).or_insert(0.0);
                *slot = slot.max(cpu);
            }
        }
    }

    fn total(&self) -> f64 {
        self.seen.values().sum()
    }
}

fn cpu_percent(cpu_seconds: f64, wall_seconds: f64) -> f64 {
    cpu_seconds / wall_seconds * 100.0
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Les dépassements de seuil, un message chacun (vide : tout est sous les seuils).
fn exceeded(measures: &[(&str, f64, f64)]) -> Vec<String> {
    measures
        .iter()
        .filter(|(_, value, limit)| value > limit)
        .map(|(name, value, limit)| format!("{name} : {value:.1} > seuil {limit:.1}"))
        .collect()
}

// --- Le vrai exécutable -----------------------------------------------------------------------------------------

/// Un test à la fois : ils affichent des fenêtres et se mesurent entre eux.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// C30 se mesure sur un exécutable optimisé : en debug, Slint et le rendu logiciel coûtent plusieurs fois plus.
fn require_release() {
    if cfg!(debug_assertions) {
        panic!("C30 se mesure en release : cargo test --release -p utsushi-app --test recette");
    }
}

fn window_of(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant, vivant pendant l'énumération.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner = 0u32;
        let mut title = [0u16; 64];
        // SAFETY : fenêtre énumérée par le système, tampon local.
        let len = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            GetWindowTextW(hwnd, &mut title)
        };
        let title = String::from_utf16_lossy(&title[..usize::try_from(len).unwrap_or(0)]);
        // SAFETY : fenêtre énumérée par le système.
        if owner == search.pid && title == "Utsushi" && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            search.found = Some(hwnd);
        }
        BOOL(i32::from(search.found.is_none()))
    }
    let mut search = Search { pid, found: None };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

/// Le vrai lecteur, dans un dossier de données temporaire. Tué à la chute s'il tourne encore.
struct Player {
    child: Child,
    root: PathBuf,
    spawned: Instant,
}

impl Player {
    fn launch(tag: &str, file: Option<&Path>) -> Player {
        let _ = (commun::child_exe("utsushi-decode"), commun::child_exe("utsushi-analyze-child"));
        let root = std::env::temp_dir().join(format!("utsushi-recette-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local = root.join("local");
        std::fs::create_dir_all(&local).expect("dossier temporaire");
        commun::assert_children_readable_by_appcontainer();
        let mut command = Command::new(env!("CARGO_BIN_EXE_utsushi"));
        command
            .current_dir(&root)
            .env("LOCALAPPDATA", &local)
            // Le lecteur de l'utilisateur n'est jamais joint (instance unique : sous-lot 2.2) ; sans effet avant elle.
            .env("UTSUSHI_TEST_PIPE_TAG", format!("recette-{tag}-{}", std::process::id()));
        if let Some(file) = file {
            command.arg(file);
        }
        let spawned = Instant::now();
        let child = command.spawn().expect("lancement de utsushi.exe");
        Player { child, root, spawned }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Attend la fenêtre du lecteur ; rend le délai depuis le lancement.
    fn wait_window(&self) -> (HWND, Duration) {
        loop {
            if let Some(hwnd) = window_of(self.pid()) {
                return (hwnd, self.spawned.elapsed());
            }
            assert!(self.spawned.elapsed() < Duration::from_secs(20), "fenêtre du lecteur introuvable");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().expect("attente").is_none()
    }

    /// Ferme la fenêtre (message posté sur elle) et attend la sortie, code 0.
    fn close(&mut self, hwnd: HWND) {
        // SAFETY : message posté sur la fenêtre de notre propre processus fils.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.child.try_wait().expect("attente") {
                assert!(status.success(), "sortie en erreur : {status}");
                return;
            }
            assert!(Instant::now() < end, "le lecteur ne s'est pas arrêté à la fermeture de sa fenêtre");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Les processus d'une exécution, vus à chaque échantillon : le principal, l'analyse et le décodage.
#[derive(Default)]
struct Census {
    names: BTreeSet<String>,
    pids: BTreeSet<u32>,
    /// (pid du propriétaire, description) de tous les sockets vus dans l'arbre.
    sockets: Vec<(u32, String)>,
    samples: u32,
}

impl Census {
    fn sample(&mut self, root: u32) {
        let family = tree(root);
        let pids: Vec<u32> = family.iter().map(|p| p.pid).collect();
        self.names.extend(family.iter().map(|p| p.exe.clone()));
        self.pids.extend(pids.iter().copied());
        for row in sockets_of(&pids) {
            self.sockets.push((row.pid, format!("pid {} : {}", row.pid, row.what)));
        }
        self.samples += 1;
    }

    /// Les sockets de tout l'arbre sauf ceux de `ignored` : le processus de test lui-même, que les autres tests du
    /// binaire (contrôle négatif) ouvrent légitimement. Tout autre descendant avec un socket compte.
    fn sockets_outside(&self, ignored: u32) -> Vec<&String> {
        self.sockets.iter().filter(|(pid, _)| *pid != ignored).map(|(_, what)| what).collect()
    }

    /// `expected` : les noms d'exécutables qu'il a fallu voir ; aucun socket TCP ni UDP chez aucun d'eux.
    fn assert_without_socket(&self, expected: &[&str], context: &str) {
        for exe in expected {
            assert!(self.names.contains(*exe), "{context} : {exe} jamais vu parmi {:?}", self.names);
        }
        let open = self.sockets_outside(std::process::id());
        assert!(open.is_empty(), "{context} : sockets ouverts : {open:?}");
        println!(
            "C18 {context} : {} échantillons, processus vus {:?} ({} pid), aucun socket TCP ni UDP",
            self.samples,
            self.names,
            self.pids.len()
        );
    }
}

/// Échantillonne l'arbre d'un processus et ses sockets sans pause longue, depuis un fil : le processus d'analyse ne
/// vit que quelques dizaines de millisecondes (il sort après sa réponse) et un échantillon par quart de seconde le
/// manquerait.
struct Watcher {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Census>,
}

impl Watcher {
    fn start(root: u32) -> Watcher {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut census = Census::default();
            while !flag.load(Ordering::Relaxed) {
                census.sample(root);
                std::thread::sleep(Duration::from_millis(2));
            }
            census
        });
        Watcher { stop, thread }
    }

    fn finish(self) -> Census {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().expect("fil d'échantillonnage")
    }
}

// --- Tests de CI (sans GPU) --------------------------------------------------------------------------------------

#[test]
fn given_a_synthetic_tcp_table_when_parsed_then_pid_and_port_are_read_from_the_right_offsets() {
    let mut buffer = 2u32.to_ne_bytes().to_vec();
    for (port, pid) in [(8080u16, 1234u32), (443, 99)] {
        let mut row = [0u8; 24];
        row[8..12].copy_from_slice(&u32::from(port.to_be()).to_ne_bytes());
        row[20..24].copy_from_slice(&pid.to_ne_bytes());
        buffer.extend_from_slice(&row);
    }
    let rows = parse_owner_table(&buffer, 24, 8, 20, "TCP IPv4");
    assert_eq!(
        rows,
        vec![
            SocketRow { pid: 1234, what: "TCP IPv4 port local 8080".into() },
            SocketRow { pid: 99, what: "TCP IPv4 port local 443".into() },
        ]
    );
    assert!(parse_owner_table(&[], 24, 8, 20, "TCP IPv4").is_empty(), "table vide ou tronquée");
    assert!(parse_owner_table(&5u32.to_ne_bytes(), 24, 8, 20, "x").is_empty(), "lignes annoncées mais absentes");
}

/// Contrôle négatif de C18 : le listeur voit un vrai socket de ce processus, TCP et UDP ; sans cela, « aucun socket »
/// pourrait venir d'un listeur aveugle.
#[test]
fn given_open_tcp_and_udp_sockets_when_listed_then_they_are_found_and_then_gone_once_closed() {
    // Ses sockets sont ceux de ce processus : pas pendant qu'un test C18 compte les sockets du même processus.
    let _serial = one_at_a_time();
    let pid = std::process::id();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("socket TCP");
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("socket UDP");
    let (tcp_port, udp_port) = (tcp.local_addr().expect("adresse").port(), udp.local_addr().expect("adresse").port());
    let found: Vec<String> = sockets_of(&[pid]).into_iter().map(|row| row.what).collect();
    assert!(found.contains(&format!("TCP IPv4 port local {tcp_port}")), "TCP absent : {found:?}");
    assert!(found.contains(&format!("UDP IPv4 port local {udp_port}")), "UDP absent : {found:?}");
    drop((tcp, udp));
    let after: Vec<String> = sockets_of(&[pid]).into_iter().map(|row| row.what).collect();
    assert!(!after.iter().any(|w| w.ends_with(&format!("port local {tcp_port}"))), "{after:?}");
    assert!(!after.iter().any(|w| w.ends_with(&format!("port local {udp_port}"))), "{after:?}");
}

#[test]
fn given_a_process_with_children_when_its_tree_is_read_then_children_are_found_and_unrelated_processes_are_not() {
    let mut sleeper = Command::new("cmd").args(["/C", "ping -n 4 127.0.0.1 > nul"]).spawn().expect("cmd");
    let mut found = false;
    for _ in 0..30 {
        if tree(sleeper.id()).iter().any(|p| p.exe == "ping.exe") {
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let family = tree(sleeper.id());
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    assert!(found, "le fils de cmd.exe n'est pas dans l'arbre : {family:?}");
    assert!(family.iter().all(|p| p.pid == family[0].pid || p.parent != 0), "{family:?}");
    assert!(!family.iter().any(|p| p.pid == std::process::id()), "le test lui-même n'est pas un descendant");
}

fn fake(pid: u32, parent: u32, exe: &str, created: Option<u64>) -> Proc {
    Proc { pid, parent, exe: exe.to_string(), created }
}

/// Windows réutilise les PID : un processus créé avant le parent qui porte ce PID n'est pas son fils.
#[test]
fn given_a_process_created_before_the_parent_when_the_tree_is_computed_then_it_and_its_descendants_are_excluded() {
    let all = [
        fake(1000, 0, "principal.exe", Some(2_000)),
        fake(4242, 1000, "etranger.exe", Some(1_000)),
        fake(4243, 4242, "descendant-etranger.exe", Some(1_500)),
        fake(2001, 1000, "fils.exe", Some(2_100)),
    ];
    let mut family: Vec<u32> = tree_of(&all, 1000).iter().map(|p| p.pid).collect();
    family.sort_unstable();
    assert_eq!(family, vec![1000, 2001], "le processus créé avant le parent, et son descendant, restent dans l'arbre");
}

#[test]
fn given_a_real_child_and_a_grandchild_when_the_tree_is_computed_then_they_are_present() {
    let all = [
        fake(1000, 0, "principal.exe", Some(2_000)),
        // Créé au même instant que son parent : encore un fils.
        fake(2001, 1000, "fils.exe", Some(2_000)),
        fake(2002, 2001, "petit-fils.exe", Some(2_500)),
        fake(3000, 0, "etranger.exe", Some(2_600)),
    ];
    let mut family: Vec<u32> = tree_of(&all, 1000).iter().map(|p| p.pid).collect();
    family.sort_unstable();
    assert_eq!(family, vec![1000, 2001, 2002], "un vrai fils et un vrai petit-fils doivent rester dans l'arbre");
}

/// Une date illisible ne prouve rien : le processus est gardé, pour ne jamais cacher un socket.
#[test]
fn given_an_unreadable_creation_date_when_the_tree_is_computed_then_the_process_is_kept() {
    let all = [
        fake(1000, 0, "principal.exe", Some(2_000)),
        fake(2001, 1000, "date-illisible.exe", None),
        fake(2002, 1000, "fils.exe", Some(2_100)),
        fake(1001, 0, "parent-illisible.exe", None),
        fake(2003, 1001, "fils-de-parent-illisible.exe", Some(1_000)),
    ];
    let mut family: Vec<u32> = tree_of(&all, 1000).iter().map(|p| p.pid).collect();
    family.sort_unstable();
    assert_eq!(family, vec![1000, 2001, 2002], "une date de création illisible exclurait un processus à tort");
    let mut other: Vec<u32> = tree_of(&all, 1001).iter().map(|p| p.pid).collect();
    other.sort_unstable();
    assert_eq!(other, vec![1001, 2003], "un parent dont la date est illisible doit garder ses fils présumés");
}

/// Le principal peut avoir quitté l'instantané : ses fils présumés restent cherchés (C18 ne doit jamais cacher un socket).
#[test]
fn given_a_root_absent_from_the_list_when_the_tree_is_computed_then_its_presumed_children_are_kept() {
    let all = [
        fake(2001, 1000, "fils.exe", Some(2_100)),
        fake(2002, 2001, "petit-fils.exe", Some(2_500)),
        fake(3000, 0, "etranger.exe", Some(2_600)),
    ];
    let mut family: Vec<u32> = tree_of(&all, 1000).iter().map(|p| p.pid).collect();
    family.sort_unstable();
    assert_eq!(family, vec![2001, 2002], "un principal absent de la liste ne doit pas faire perdre ses fils");
}

#[test]
fn given_a_synthetic_census_when_sockets_are_checked_then_only_the_test_process_is_ignored() {
    let own = std::process::id();
    let mut census = Census::default();
    census.sockets.push((own, format!("pid {own} : TCP 1")));
    assert!(census.sockets_outside(own).is_empty(), "le socket du processus de test est ignoré");
    census.sockets.push((own + 1, format!("pid {} : UDP 2", own + 1)));
    let open = census.sockets_outside(own);
    assert_eq!(open.len(), 1, "{open:?}");
    assert!(open[0].contains(&format!("pid {}", own + 1)));
}

#[test]
fn given_a_measure_above_a_threshold_when_checked_then_the_test_fails_with_its_name() {
    let within = [("cpu", 5.8, CPU_PLAYBACK_MAX_PCT), ("mémoire", 139.0, RESIDENT_MAX_MB)];
    assert!(exceeded(&within).is_empty());
    let over =
        [("cpu", 12.5, CPU_PLAYBACK_MAX_PCT), ("mémoire", 139.0, RESIDENT_MAX_MB), ("fenêtre", 301.0, WINDOW_MAX_MS)];
    let failures = exceeded(&over);
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(failures[0].starts_with("cpu") && failures[1].starts_with("fenêtre"), "{failures:?}");
    assert!((cpu_percent(1.2, 20.0) - 6.0).abs() < 1e-9);
    assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
}

// --- Recette sur le vrai exécutable (C1, C18) --------------------------------------------------------------------

/// C1 et C18 : le vrai lecteur lit 10 s de vidéo ; les trois processus sont échantillonnés sans pause tout du long.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_the_real_player_reading_ten_seconds_when_its_three_processes_are_listed_then_none_has_a_socket() {
    let _ = GPU;
    let _serial = one_at_a_time();
    let mut player = Player::launch("c1-c18", Some(&commun::video(TEN_SECONDS)));
    let watcher = Watcher::start(player.pid());
    let (hwnd, _) = player.wait_window();
    let playing_since = Instant::now();
    let mut cpu = CpuMeter::default();
    let mut decoder_alive_late = false;
    while playing_since.elapsed() < Duration::from_secs(10) {
        assert!(player.is_running(), "le lecteur s'est arrêté pendant la lecture");
        cpu.sample(player.pid());
        // Le décodeur est encore là vers la fin des 10 s : la lecture n'est pas morte en route.
        decoder_alive_late |=
            playing_since.elapsed() > Duration::from_secs(8) && tree(player.pid()).iter().any(|p| p.exe == DECODE_EXE);
        // SAFETY : fenêtre de notre propre processus fils.
        assert!(!unsafe { IsHungAppWindow(hwnd) }.as_bool(), "la fenêtre ne répond plus");
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(decoder_alive_late, "le processus de décodage n'est plus là après 8 s de lecture");
    let decoder_cpu: f64 =
        tree(player.pid()).iter().filter(|p| p.exe == DECODE_EXE).filter_map(|p| cpu_seconds(p.pid)).sum();
    assert!(decoder_cpu > 0.2, "le décodeur n'a presque rien calculé ({decoder_cpu:.2} s de processeur en 10 s)");
    player.close(hwnd);
    let census = watcher.finish();
    census.assert_without_socket(&[MAIN_EXE, DECODE_EXE], "lecture de 10 s");
    let orphans: Vec<_> =
        processes().into_iter().filter(|p| census.pids.contains(&p.pid) && p.pid != player.pid()).collect();
    assert!(orphans.is_empty(), "des fils survivent au principal : {orphans:?}");
}

/// C9 et C18 sur le vrai exécutable : un MP4 tronqué ne tue ni la fenêtre ni le principal, et il n'ouvre aucun socket.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_a_truncated_mp4_on_the_command_line_when_the_real_player_runs_then_it_stays_responsive_without_sockets() {
    let _serial = one_at_a_time();
    let scratch = Scratch::new("recette-tronque");
    let bytes = std::fs::read(commun::video(TEN_SECONDS)).expect("vidéo de synthèse");
    let truncated = scratch.write("DEMO-tronque.mp4", &bytes[..bytes.len() / 3]);
    let mut player = Player::launch("tronque", Some(&truncated));
    let watcher = Watcher::start(player.pid());
    let (hwnd, _) = player.wait_window();
    let watching = Instant::now();
    while watching.elapsed() < Duration::from_secs(4) {
        assert!(player.is_running(), "le lecteur s'est arrêté sur un fichier tronqué");
        // SAFETY : fenêtre de notre propre processus fils.
        assert!(!unsafe { IsHungAppWindow(hwnd) }.as_bool(), "la fenêtre ne répond plus");
        std::thread::sleep(Duration::from_millis(100));
    }
    player.close(hwnd);
    watcher.finish().assert_without_socket(&[MAIN_EXE], "fichier tronqué");
}

/// C18, processus d'analyse : il sort quelques millisecondes après sa réponse, un échantillonnage ne l'attrape pas à
/// coup sûr. On le lance donc comme le principal le fait (même superviseur, mêmes politiques) et on le **retient**
/// après sa poignée de main (il attend l'`Open`) le temps de lister ses sockets, puis on le laisse finir sa sonde.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_the_analysis_process_held_after_its_handshake_when_its_sockets_are_listed_then_there_is_none() {
    let _serial = one_at_a_time();
    let supervisor = Supervisor::new().expect("superviseur");
    let spec = ChildSpec {
        exe: commun::child_exe("utsushi-analyze-child"),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Default::default(),
    };
    let mut child = supervisor.spawn(&spec, Peer::Analyze, Timeouts::default()).expect("processus d'analyse");
    let waiting = Instant::now();
    loop {
        match child.next_event(Duration::from_millis(50)) {
            Some(ChildEvent::Message(Message::Hello { .. })) => break,
            Some(other) => panic!("événement inattendu avant la poignée de main : {other:?}"),
            None => assert!(waiting.elapsed() < Duration::from_secs(20), "pas de poignée de main de l'analyse"),
        }
    }
    let own = std::process::id();
    let mut census = Census::default();
    for _ in 0..10 {
        census.sample(own);
        assert!(child.is_running(), "le processus d'analyse a quitté avant son Open");
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(census.pids.contains(&child.pid()), "le processus d'analyse n'est pas dans l'arbre du test");
    let own_exe = tree(own)[0].exe.clone();
    census.assert_without_socket(&[own_exe.as_str(), ANALYZE_EXE], "processus d'analyse retenu");
    // Il finit sa sonde et sort seul (docs/PROCESSUS.md) : la sonde reste faisable après l'attente.
    let file = std::fs::File::open(commun::video(TEN_SECONDS)).expect("vidéo de synthèse");
    child.open(&file, 1, 0).expect("Open");
    let mut probed = false;
    loop {
        match child.next_event(Duration::from_millis(50)) {
            Some(ChildEvent::Message(Message::Probe(_))) => probed = true,
            Some(ChildEvent::Failed(Failure::Exited(0))) => break,
            Some(other) => panic!("événement inattendu pendant la sonde : {other:?}"),
            None => assert!(waiting.elapsed() < Duration::from_secs(40), "la sonde n'aboutit pas"),
        }
    }
    assert!(probed, "le processus d'analyse est sorti sans sonde");
}

/// C18 pour le fils du son (issue #10) : le vrai `utsushi-audio.exe`, lance comme le principal le fait (meme
/// superviseur, memes politiques, meme profil AppContainer `utsushi.audio`, meme section PCM), est echantillonne sans
/// pause du `Hello` jusqu'a la fin d'un vrai WAV decode dans le fils : aucun socket TCP ni UDP n'apparait.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_the_audio_process_decoding_a_wav_when_its_sockets_are_listed_then_there_is_none() {
    let _serial = one_at_a_time();
    let scratch = Scratch::new("audio-c18");
    let wav = scratch.write("ZZ-TEST-son.wav", &wav_bytes(48_000, 24_000));
    let supervisor = Supervisor::new().expect("superviseur");
    let mut ring = PcmRingReader::create(AUDIO_RING_CAPACITY_BYTES).expect("section PCM");
    let spec = audio_child_spec(commun::child_exe("utsushi-audio"));
    let (mut child, expected_handle) = supervisor
        .spawn_with_section(&spec, Peer::Audio, ring.section_handle(), ring.capacity_bytes(), Timeouts::default())
        .expect("processus du son");
    let own = std::process::id();
    let mut census = Census::default();
    let started = Instant::now();
    loop {
        match child.next_event(Duration::from_millis(50)) {
            Some(ChildEvent::Message(Message::Hello { .. })) => break,
            Some(other) => panic!("evenement inattendu avant la poignee de main : {other:?}"),
            None => assert!(started.elapsed() < Duration::from_secs(20), "pas de poignee de main du son"),
        }
    }
    // Le fils attend son `Open` : il est retenu le temps de lister ses sockets, comme celui de l'analyse.
    for _ in 0..10 {
        census.sample(own);
        assert!(child.is_running(), "le fils du son a quitte avant son Open");
        std::thread::sleep(Duration::from_millis(30));
    }
    let file = std::fs::File::open(&wav).expect("WAV de synthese");
    child.open(&file, 1, 0).expect("Open");
    let mut blocks = 0u32;
    loop {
        match child.next_event(Duration::from_millis(50)) {
            Some(ChildEvent::Message(Message::AudioRingInit(init))) => {
                ring.accept_init(&init, expected_handle).expect("AudioRingInit valide");
            }
            Some(ChildEvent::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, .. })) => {
                blocks += 1;
                census.sample(own);
                child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("AudioBlockRelease");
            }
            Some(ChildEvent::Message(Message::Eos { .. })) => break,
            Some(other) => panic!("evenement inattendu pendant le decodage : {other:?}"),
            None => assert!(started.elapsed() < Duration::from_secs(40), "le fils du son n'atteint pas la fin du flux"),
        }
    }
    assert!(blocks > 0, "le fils du son n'a produit aucun bloc PCM");
    for _ in 0..3 {
        census.sample(own);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(census.pids.contains(&child.pid()), "le fils du son n'est pas dans l'arbre du test");
    let own_exe = tree(own)[0].exe.clone();
    census.assert_without_socket(&[own_exe.as_str(), AUDIO_EXE], "fils du son, decodage d'un WAV");
}

/// WAV mono 16 bits de `frames` echantillons (sinus de 440 Hz) : en-tete RIFF de 44 octets puis les donnees.
fn wav_bytes(sample_rate: u32, frames: u32) -> Vec<u8> {
    let data_len = frames * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for n in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * n as f32 / sample_rate as f32;
        out.extend_from_slice(&((phase.sin() * 8000.0) as i16).to_le_bytes());
    }
    out
}

// --- Recette du moteur avec les vrais fils (C1, erreurs, seek, C18) ----------------------------------------------

/// C1, C3, C8, C9 et C18 : lecture de 10 s en cadence réelle, seek, erreur, nouveau fichier, sockets de chaque
/// processus tout du long (le processus du test porte le moteur, comme le principal ; ses deux fils sont les vrais).
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_ten_seconds_then_a_seek_then_an_error_then_a_new_file_when_sockets_are_listed_then_there_is_none() {
    let _serial = one_at_a_time();
    let scratch = Scratch::new("recette-moteur");
    let bytes = std::fs::read(commun::video(TEN_SECONDS)).expect("vidéo de synthèse");
    let truncated = scratch.write("DEMO-tronque.mp4", &bytes[..bytes.len() / 3]);
    let mut harness = Harness::new();
    let watcher = Watcher::start(std::process::id());

    harness.open(&commun::video(TEN_SECONDS));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(_))), "lecture non démarrée : {events:?}");
    let started_at = Instant::now();
    let mut seen = Vec::new();
    loop {
        let events = harness.collect(Duration::from_millis(250));
        let ended = events.iter().any(|e| matches!(e, Event::Ended));
        seen.extend(events);
        if ended {
            break;
        }
        assert!(started_at.elapsed() < Duration::from_secs(20), "la fin de la vidéo n'est jamais annoncée");
    }
    let played = started_at.elapsed();
    assert!(
        (Duration::from_millis(9_000)..=Duration::from_millis(12_000)).contains(&played),
        "10 s de vidéo à 60 i/s lues en {played:?} : pas en cadence réelle"
    );
    let marks = positions(&seen);
    assert!(marks.len() >= 30, "trop peu de positions annoncées : {}", marks.len());
    assert!(marks.windows(2).all(|w| w[0] <= w[1]), "positions non croissantes");
    assert!(*marks.last().expect("position") >= 9_500_000, "dernière position {:?}", marks.last());
    println!(
        "C1 moteur : 600 images (10 s à 60 i/s) lues jusqu'à la fin en {played:?}, {} positions annoncées",
        marks.len()
    );

    // C3 : un seek rejoue à partir de la cible, rien d'antérieur.
    let target = 5_000_000;
    harness.seek(target);
    let events = harness.wait_for(WAIT, |e| matches!(e, Event::Position { us, .. } if *us >= target));
    assert!(positions(&events).iter().all(|us| *us >= target - 500_000), "image antérieure au seek : {events:?}");

    // C9 : erreur lisible, puis le moteur accepte un nouveau fichier (C8).
    harness.open(&truncated);
    let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    assert!(failure_kind(&events).is_some(), "une erreur est attendue sur un fichier tronqué : {events:?}");
    harness.open(&commun::video(TEN_SECONDS));
    let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(matches!(events.last(), Some(Event::Started(_))), "le moteur ne rejoue pas après une erreur : {events:?}");

    let own = tree(std::process::id())[0].exe.clone();
    watcher
        .finish()
        .assert_without_socket(&[own.as_str(), DECODE_EXE], "moteur : lecture, seek, erreur, nouveau fichier");
}

// --- Consommation (C30) -------------------------------------------------------------------------------------------

/// C30, lecture : le vrai lecteur lit 20 s de H.264 1080p60 en décodage matériel.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_a_1080p60_h264_when_read_for_20_seconds_then_cpu_resident_memory_and_window_time_stay_under_the_thresholds() {
    require_release();
    let _serial = one_at_a_time();
    let mut player = Player::launch("c30-lecture", Some(&commun::video(LONG_PLAY)));
    let (hwnd, window_ms) = player.wait_window();
    let window_ms = window_ms.as_secs_f64() * 1000.0;
    // La première seconde sert au démarrage du décodage : la mesure de 20 s commence ensuite.
    std::thread::sleep(Duration::from_secs(2));
    let mut cpu = CpuMeter::default();
    cpu.sample(player.pid());
    let (cpu_start, wall_start) = (cpu.total(), Instant::now());
    let mut resident = Vec::new();
    let mut decoder_resident = Vec::new();
    while wall_start.elapsed() < Duration::from_secs(20) {
        assert!(player.is_running(), "le lecteur s'est arrêté pendant la mesure");
        cpu.sample(player.pid());
        resident.extend(resident_mb(player.pid()));
        decoder_resident
            .extend(tree(player.pid()).iter().filter(|p| p.exe == DECODE_EXE).filter_map(|p| resident_mb(p.pid)));
        std::thread::sleep(Duration::from_millis(500));
    }
    cpu.sample(player.pid());
    let wall = wall_start.elapsed().as_secs_f64();
    let cpu_pct = cpu_percent(cpu.total() - cpu_start, wall);
    let resident_max = resident.iter().copied().fold(0.0, f64::max);
    println!(
        "C30 lecture 1080p60, {wall:.1} s : CPU total (principal et fils) {cpu_pct:.1} % d'un cœur (seuil {CPU_PLAYBACK_MAX_PCT}) ; \
         mémoire résidente du principal : médiane {:.0} Mo, maximum {resident_max:.0} Mo (seuil {RESIDENT_MAX_MB}) ; \
         décodage : maximum {:.0} Mo ; fenêtre {window_ms:.0} ms depuis le lancement (seuil {WINDOW_MAX_MS})",
        median(resident.clone()),
        decoder_resident.iter().copied().fold(0.0, f64::max),
    );
    player.close(hwnd);
    let failures = exceeded(&[
        ("CPU lecture 1080p60 (% d'un cœur)", cpu_pct, CPU_PLAYBACK_MAX_PCT),
        ("mémoire résidente du principal (Mo)", resident_max, RESIDENT_MAX_MB),
        ("fenêtre depuis le lancement (ms)", window_ms, WINDOW_MAX_MS),
    ]);
    assert!(failures.is_empty(), "C30 dépassé : {failures:?}");
}

/// C30, repos : le lecteur sans fichier pendant 60 s.
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_the_player_idle_for_60_seconds_when_its_cpu_is_measured_then_it_stays_under_the_threshold() {
    require_release();
    let _serial = one_at_a_time();
    let mut player = Player::launch("c30-repos", None);
    let (hwnd, _) = player.wait_window();
    std::thread::sleep(Duration::from_secs(2));
    let mut cpu = CpuMeter::default();
    cpu.sample(player.pid());
    let (cpu_start, wall_start) = (cpu.total(), Instant::now());
    let mut resident = Vec::new();
    while wall_start.elapsed() < Duration::from_secs(60) {
        assert!(player.is_running(), "le lecteur s'est arrêté au repos");
        cpu.sample(player.pid());
        resident.extend(resident_mb(player.pid()));
        std::thread::sleep(Duration::from_secs(1));
    }
    cpu.sample(player.pid());
    let wall = wall_start.elapsed().as_secs_f64();
    let cpu_pct = cpu_percent(cpu.total() - cpu_start, wall);
    println!(
        "C30 repos, {wall:.1} s : CPU total {cpu_pct:.2} % d'un cœur (seuil {CPU_IDLE_MAX_PCT}) ; mémoire résidente du principal : maximum {:.0} Mo",
        resident.iter().copied().fold(0.0, f64::max)
    );
    player.close(hwnd);
    let failures = exceeded(&[("CPU au repos (% d'un cœur)", cpu_pct, CPU_IDLE_MAX_PCT)]);
    assert!(failures.is_empty(), "C30 dépassé : {failures:?}");
}

/// C30, première image vidéo : du `Open` du moteur à la première image montrée, médiane de 3 démarrages à froid du
/// moteur (le démarrage de la fenêtre se mesure ci-dessus : fenêtre depuis le lancement).
#[test]
#[ignore = "exige un GPU, les fils construits et une session de bureau (scripts/verify.ps1, en release)"]
fn given_a_1080p60_h264_when_the_engine_opens_it_then_the_first_image_comes_under_the_threshold() {
    require_release();
    let _serial = one_at_a_time();
    let video = commun::video(LONG_PLAY);
    let times: Vec<f64> = (0..3)
        .map(|_| {
            let mut harness = Harness::new();
            let begun = Instant::now();
            harness.open(&video);
            let events = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
            assert!(matches!(events.last(), Some(Event::Started(_))), "lecture non démarrée : {events:?}");
            begun.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    let first_video = median(times.clone());
    println!(
        "C30 première image : médiane {first_video:.0} ms sur {times:.0?} (seuil {FIRST_VIDEO_MAX_MS}, ouverture du moteur à la première image)"
    );
    let failures = exceeded(&[("première image vidéo (ms)", first_video, FIRST_VIDEO_MAX_MS)]);
    assert!(failures.is_empty(), "C30 dépassé : {failures:?}");
}
