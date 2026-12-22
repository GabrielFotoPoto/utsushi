//! Faux fils des tests de 1.3 : un seul exécutable, plusieurs comportements (`--mode`), dont des fils
//! fautifs ou hostiles. Il parle le vrai protocole de `utsushi-ipc` sur son entrée et sa sortie standard.
//! Le décodage réel relève de 1.4 : ici, aucune image n'est décodée.
//!
//! Options : `--mode <comportement>`, `--role analyze|decode` (défaut decode), `--report <fichier>`
//! (rapport `clé=valeur` écrit **avant** de répondre au principal, pour que le test le lise sans course),
//! `--probe <valeurs>` (poignées du principal à chercher), `--harden 0|1` (défaut 1).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::time::Duration;

use utsushi_ipc::{
    ColorMatrix, ErrorCode, Message, PoolInit, Role, SubtitleImageHeader, encode_frame, read_message, write_message,
};
use utsushi_process::child_side;
use windows::Win32::Foundation::{CloseHandle, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
use windows::Win32::System::JobObjects::{
    JOB_OBJECT_UILIMIT_HANDLES, JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
    QueryInformationJobObject,
};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::core::w;

/// Plafond de l'exploration des valeurs de poignées (les poignées d'un processus sont de petits multiples de 4).
const HANDLE_SCAN_LIMIT: usize = 0x10000;

struct Options {
    mode: String,
    kind: String,
    role: Role,
    report: Option<String>,
    probes: Vec<usize>,
    harden: bool,
    exit_code: Option<u32>,
}

fn options() -> Options {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    Options {
        mode: value("--mode").unwrap_or_else(|| "idle".into()),
        kind: value("--kind").unwrap_or_default(),
        role: if value("--role").as_deref() == Some("analyze") { Role::Analyze } else { Role::Decode },
        report: value("--report"),
        probes: value("--probe")
            .map(|list| list.split(',').filter_map(|v| v.parse().ok()).collect())
            .unwrap_or_default(),
        harden: value("--harden").as_deref() != Some("0"),
        exit_code: value("--exit-code").and_then(|v| v.parse().ok()),
    }
}

/// Lit tout ce qui arrive sur l'entrée standard et le garde : le test vérifie ce que le principal envoie.
struct Tee<R> {
    inner: R,
    seen: Vec<u8>,
}

impl<R: Read> Read for Tee<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.seen.extend_from_slice(&buf[..n]);
        Ok(n)
    }
}

/// Fils de sous-titres en images (v8) : lit `OpenSubtitles` et deux fenêtres, répond à la première (une image puis
/// `SubtitleWindowDone`) et se tait sur la seconde, pour que le chien de garde l'arrête à l'échéance de la fenêtre.
fn subtitle_images(input: &mut impl Read, output: &mut impl Write) -> ! {
    let Message::OpenSubtitles { epoch, .. } = expect(read_message(input).expect("lecture de OpenSubtitles")) else {
        panic!("OpenSubtitles attendu");
    };
    let Message::SubtitleWindow { from_ms, .. } = expect(read_message(input).expect("lecture de la fenêtre")) else {
        panic!("SubtitleWindow attendu");
    };
    let header = SubtitleImageHeader {
        epoch,
        start_ms: from_ms + 1_000,
        end_ms: from_ms + 2_000,
        x: 100,
        y: 900,
        width: 4,
        height: 4,
        canvas_width: 1920,
        canvas_height: 1080,
        palette_len: 2,
        data_len: 2 * 4 + 4 * 4,
    };
    send(output, Message::SubtitleImage(header));
    send(output, Message::SubtitleImageData { epoch, index: 0, bytes: vec![1; 24] });
    send(output, Message::SubtitleWindowDone { epoch, from_ms });
    // La seconde fenêtre reste sans réponse.
    while let Ok(Some(_)) = read_message(input) {}
    std::process::exit(0)
}

fn park() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn expect(message: Option<Message>) -> Message {
    message.expect("message attendu")
}

pub(crate) fn main() {
    let options = options();
    if let Some(path) = &options.report {
        let path = format!("{path}.panic");
        std::panic::set_hook(Box::new(move |info| {
            let _ = std::fs::write(&path, info.to_string());
        }));
    }
    // Première instruction utile, comme le feront les vrais fils : fermer la recherche de DLL (C17).
    if options.harden {
        child_side::restrict_dll_search().expect("SetDefaultDllDirectories");
    }
    let mut input = Tee { inner: io::stdin().lock(), seen: Vec::new() };
    let mut output = io::stdout().lock();
    let mut report = Report::new(options.report.clone());

    if options.mode == "silent-handshake" {
        park();
    }
    if options.mode == "exit-before-hello" {
        // Simule un arret premature avant Hello (ex. code 4 d'echec de confinement/durcissement, ou 0).
        std::process::exit(options.exit_code.unwrap_or(4) as i32);
    }
    if options.mode == "close-stdout-before-hello" {
        // Ferme la sortie standard sans quitter pour tester la perte du tube sur un fils encore vivant.
        let raw = io::stdout().as_raw_handle();
        drop(output);
        // SAFETY : `raw` est la poignee stdout valide du processus courant, fermee une seule fois ici.
        let _ = unsafe { CloseHandle(HANDLE(raw)) };
        park();
    }
    if options.mode == "exit-on-hello" {
        // Simule un ancien fils (ex. v2) qui lit le Hello v3 du principal et quitte sans répondre.
        let _ = read_message(&mut input);
        let code = if options.role == Role::Analyze { 3 } else { 1 };
        std::process::exit(code);
    }
    // Poignée de main : on lit celle du principal avant de répondre.
    let hello = expect(read_message(&mut input).expect("lecture du Hello"));
    assert_eq!(hello, Message::Hello { role: Role::Main });

    match options.mode.as_str() {
        "inspect" => inspect(&options, &mut report),
        "load-canary" => load_canary(&mut report),
        "watch-handles" => watch_handles(options.report.clone().expect("--report")),
        _ => {}
    }
    // C44 : un fils d'une autre livraison, plus ancien (version 8, celle d'avant F.6b) ou plus récent (version 10).
    let old_ver = (utsushi_ipc::PROTOCOL_VERSION - 1) as u8;
    let future_ver = (utsushi_ipc::PROTOCOL_VERSION + 1) as u8;
    for (kind, version) in [("version", old_ver), ("version-future", future_ver)] {
        if options.mode == "hostile" && options.kind == kind {
            raw(&mut output, &[8, 0, 0, 0, 1, b'U', b'T', b'S', b'U', version, 0, options.role as u8]);
            park();
        }
    }
    if options.mode == "hostile" && options.kind == "badrole" {
        send(
            &mut output,
            Message::Hello { role: if options.role == Role::Decode { Role::Analyze } else { Role::Decode } },
        );
        park();
    }
    report.write();
    send(&mut output, Message::Hello { role: options.role });

    if matches!(options.mode.as_str(), "idle" | "inspect" | "load-canary" | "watch-handles") {
        // Reste vivant jusqu'à la fermeture du tube ou de la mort du principal.
        while let Ok(Some(_)) = read_message(&mut input) {}
        return;
    }
    if options.mode == "close-pipe" {
        // Ferme sa sortie (le principal voit la fin du flux) mais reste vivant.
        // SAFETY : la sortie standard n'est plus utilisée ensuite.
        unsafe { CloseHandle(HANDLE(io::stdout().as_raw_handle())) }.expect("fermeture");
        park();
    }

    if options.mode == "subtitle-images" {
        subtitle_images(&mut input, &mut output);
    }

    let Message::Open { epoch, file_handle, .. } = expect(read_message(&mut input).expect("lecture de l'Open")) else {
        panic!("Open attendu");
    };
    match options.mode.as_str() {
        "crash" => std::process::exit(7),
        "report-error" => send(&mut output, Message::Error { code: ErrorCode::CorruptMedia }),
        "report-error-after-pool" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            send(&mut output, Message::Error { code: ErrorCode::CorruptMedia });
            std::process::exit(0);
        }
        "no-pool" => park(),
        "read-file" => {
            read_file(file_handle, &mut input, &mut report);
            report.write();
            send(&mut output, Message::PoolInit(pool(epoch)));
            send(&mut output, Message::Eos { epoch });
            while let Ok(Some(_)) = read_message(&mut input) {}
        }
        "hostile" => hostile(&options.kind, epoch, &mut output),
        "silent-decoder" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            park();
        }
        "mute-fence" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            send(&mut output, Message::FrameReady { epoch, slot: 0, fence_val: 1, pts_us: 0 });
            // Reste à l'écoute : un fils vivant qui ne signale jamais la fence.
            while let Ok(Some(_)) = read_message(&mut input) {}
        }
        "stale-flood" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            // Attend le seek, puis envoie en masse des images de l'époque précédente.
            let Some(Message::Seek { .. }) = read_message(&mut input).expect("lecture du seek") else {
                panic!("Seek attendu");
            };
            // Borne choisie dans [65, 127] : strictement supérieure à MAX_STALE_MESSAGES (64)
            // pour déclencher `StaleFlood`, et strictement inférieure à `INBOX_LEN` (128) pour
            // ne jamais saturer la file de réception (`ReceiveQueueFull`) sous charge CPU.
            for fence_val in 1..=80 {
                send(&mut output, Message::FrameReady { epoch, slot: 0, fence_val, pts_us: 0 });
            }
            park();
        }
        "inbox-flood" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            // Attend le seek, puis envoie sans fin des messages valides sans que le principal en lise un seul.
            let Some(Message::Seek { .. }) = read_message(&mut input).expect("lecture du seek") else {
                panic!("Seek attendu");
            };
            let saturation = format!("{}.saturation", options.report.clone().expect("--report"));
            // Quand la file de réception du principal (INBOX_LEN) est pleine, son lecteur s'arrête et ferme le tube :
            // la première écriture qui échoue prouve que la saturation est acquise. Elle seule déclenche le fichier lu par le test.
            let mut fence_val = 1;
            while write_message(&mut output, &Message::FrameReady { epoch, slot: 0, fence_val, pts_us: 0 }).is_ok() {
                fence_val += 1;
            }
            std::fs::write(&saturation, "saturee").expect("rapport de saturation");
            park();
        }
        "deaf" => {
            send(&mut output, Message::PoolInit(pool(epoch)));
            park();
        }
        other => panic!("mode inconnu : {other}"),
    }
    // Les modes qui n'ont pas terminé par `park` attendent la mort annoncée par le principal.
    park();
}

fn send(output: &mut impl Write, message: Message) {
    write_message(output, &message).expect("écriture");
}

fn raw(output: &mut impl Write, bytes: &[u8]) {
    output.write_all(bytes).and_then(|()| output.flush()).expect("écriture brute");
}

fn pool(epoch: u32) -> PoolInit {
    PoolInit {
        epoch,
        luid: 1,
        width: 64,
        height: 64,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: utsushi_ipc::PixelFormat::Nv12,
        sar: None,
        rotation: utsushi_ipc::Rotation::Deg0,
        handles: vec![101, 102],
        fence: 200,
        decoder: "Fils factice".into(),
    }
}

/// Trames fautives (C15). Le fils reste ensuite en vie : c'est au principal de le tuer.
fn hostile(kind: &str, epoch: u32, output: &mut impl Write) -> ! {
    let frame = |msg: Message| {
        let mut bytes = Vec::new();
        encode_frame(&msg, &mut bytes).expect("trame valide");
        bytes
    };
    match kind {
        "oversize" => raw(output, &1_000_000u32.to_le_bytes()),
        // 2.1 : un message de contrôle (Eos) annonce 300 octets, ce que seule une sonde peut faire.
        "oversize-control" => {
            let mut bytes = 300u32.to_le_bytes().to_vec();
            bytes.push(7);
            bytes.extend_from_slice(&[0; 299]);
            raw(output, &bytes);
        }
        "empty" => raw(output, &0u32.to_le_bytes()),
        "tag" => raw(output, &[2, 0, 0, 0, 99, 0]),
        "trailing" => {
            // Eos (9 octets) avec un octet de trop.
            raw(output, &[6, 0, 0, 0, 7, 1, 0, 0, 0, 0]);
        }
        "truncated" => {
            let full = frame(Message::Eos { epoch });
            raw(output, &full[..full.len() - 2]);
            std::process::exit(0);
        }
        // Messages valides, hors séquence.
        "frame-before-pool" => send(output, Message::FrameReady { epoch, slot: 0, fence_val: 1, pts_us: 0 }),
        "two-pools" => {
            send(output, Message::PoolInit(pool(epoch)));
            send(output, Message::PoolInit(pool(epoch)));
        }
        "frame-after-eos" => {
            send(output, Message::PoolInit(pool(epoch)));
            send(output, Message::Eos { epoch });
            send(output, Message::FrameReady { epoch, slot: 0, fence_val: 1, pts_us: 0 });
        }
        "wrong-direction" => {
            send(output, Message::PoolInit(pool(epoch)));
            send(output, Message::FrameRelease { epoch, slot: 0, fence_val: 1 });
        }
        other => panic!("sorte hostile inconnue : {other}"),
    }
    park()
}

/// C14 : lit la poignée reçue, tente d'y écrire, note ses indicateurs.
fn read_file(value: u64, input: &mut Tee<io::StdinLock<'_>>, report: &mut Report) {
    let handle = value as usize as RawHandle;
    // SAFETY : `value` est la valeur de la poignée que le principal vient de dupliquer dans ce processus.
    let mut file = unsafe { File::from_raw_handle(handle) };
    let mut head = [0u8; 8];
    let read = file.read(&mut head).map(|n| head[..n].to_vec());
    report.put("read_head", format!("{:?}", read.ok()));
    // Écriture d'essai : elle doit échouer (poignée en lecture seule).
    let write = file.write(b"x");
    report.put("write_denied", write.is_err().to_string());
    report.put("write_code", write.err().and_then(|e| e.raw_os_error()).unwrap_or(0).to_string());
    report.put("handle_inheritable", is_inheritable(value as usize).to_string());
    report.put("command_line", std::env::args().collect::<Vec<_>>().join(" "));
    report.put("stdin_bytes", format!("{:?}", input.seen));
}

/// C35 et C36 : poignées héritées, poignées du principal connues, politiques, création de processus.
fn inspect(options: &Options, report: &mut Report) {
    let inherited: Vec<usize> = (4..HANDLE_SCAN_LIMIT).step_by(4).filter(|v| is_inheritable(*v)).collect();
    report.put("inherited", format!("{inherited:?}"));
    let (stdin, stdout) = (io::stdin().as_raw_handle() as usize, io::stdout().as_raw_handle() as usize);
    report.put("stdin", stdin.to_string());
    report.put("stdout", stdout.to_string());
    // Une valeur de poignée du principal peut désigner, dans le fils, une poignée **à lui** (les numéros ne sont pas
    // uniques d'un processus à l'autre : coïncidence vue sur la CI). Seule une poignée héritable, autre que ses deux
    // extrémités de tube, est une fuite du principal.
    for probe in &options.probes {
        let leaked = is_inheritable(*probe) && *probe != stdin && *probe != stdout;
        report.put(&format!("probe_{probe}"), leaked.to_string());
    }
    let policies = child_side::current_policies().expect("politiques");
    report.put("no_child_process", policies.no_child_process.to_string());
    report.put("no_remote_images", policies.no_remote_images.to_string());
    report.put("control_flow_guard", policies.control_flow_guard.to_string());
    let spawn = std::process::Command::new("C:\\Windows\\System32\\cmd.exe").args(["/c", "exit", "0"]).status();
    report.put("child_process_created", spawn.is_ok().to_string());
    report.put("job_ui_handles", job_ui_handles_limited().to_string());
}

/// C17 : charge par un nom seul une DLL placée dans le dossier de travail.
fn load_canary(report: &mut Report) {
    // SAFETY : chargement d'essai d'une DLL de test ; la recherche large est précisément ce qu'on éprouve.
    let loaded = unsafe { LoadLibraryW(w!("utsushi-canary.dll")) };
    report.put("canary_loaded", loaded.is_ok().to_string());
}

fn is_valid(value: usize) -> bool {
    let mut flags = 0u32;
    // SAFETY : interrogation d'une valeur de poignée quelconque ; `flags` est une sortie locale.
    unsafe { GetHandleInformation(HANDLE(value as RawHandle), &mut flags) }.is_ok()
}

fn is_inheritable(value: usize) -> bool {
    let mut flags = 0u32;
    // SAFETY : comme `is_valid`.
    unsafe { GetHandleInformation(HANDLE(value as RawHandle), &mut flags) }.is_ok()
        && flags & HANDLE_FLAG_INHERIT.0 != 0
}

/// Rapport `clé=valeur`, une ligne par entrée.
struct Report {
    path: Option<String>,
    lines: Vec<String>,
}

impl Report {
    fn new(path: Option<String>) -> Report {
        Report { path, lines: Vec::new() }
    }

    fn put(&mut self, key: &str, value: String) {
        self.lines.push(format!("{key}={value}"));
    }

    fn write(&self) {
        if let Some(path) = &self.path {
            std::fs::write(path, self.lines.join("\n")).expect("rapport");
        }
    }
}

/// Écrit en boucle la liste des poignées valides de ce processus dans `<rapport>.handles` (écriture
/// atomique par renommage) : le test y lit les poignées que le principal a pu dupliquer ici.
fn watch_handles(report: String) {
    std::thread::spawn(move || {
        let (path, temporary) = (format!("{report}.handles"), format!("{report}.handles.tmp"));
        loop {
            let handles: Vec<usize> = (4..HANDLE_SCAN_LIMIT).step_by(4).filter(|v| is_valid(*v)).collect();
            if std::fs::write(&temporary, format!("{handles:?}")).is_ok() {
                let _ = std::fs::rename(&temporary, &path);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
}

/// Le job du processus limite-t-il l'accès aux objets d'interface des autres processus ?
fn job_ui_handles_limited() -> bool {
    let mut limits = JOBOBJECT_BASIC_UI_RESTRICTIONS::default();
    // SAFETY : sans poignée, la requête porte sur le job du processus courant ; la sortie est locale et dimensionnée.
    let queried = unsafe {
        QueryInformationJobObject(
            None,
            JobObjectBasicUIRestrictions,
            (&raw mut limits).cast(),
            size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            None,
        )
    };
    queried.is_ok() && limits.UIRestrictionsClass.0 & JOB_OBJECT_UILIMIT_HANDLES.0 != 0
}
