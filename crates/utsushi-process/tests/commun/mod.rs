//! Aides des tests d'intégration : dossier temporaire, lancement du faux fils, attente d'événements.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_ipc::{Kind, Message, Peer};
use utsushi_process::{Child, ChildSpec, Event, Failure, Policies, Supervisor, Timeouts};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// Dossier temporaire propre à un test, supprimé à la fin.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("utsushi-process-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        Scratch(dir)
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.file(name);
        std::fs::write(&path, bytes).expect("fichier temporaire");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("dossier conservé pour diagnostic : {}", self.0.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Chemin d'un exemple construit par `cargo test` (`target/<profil>/examples/<nom>`), `.exe` ajouté
/// sauf si le nom a déjà une extension.
pub fn example(name: &str) -> PathBuf {
    let tests_exe = std::env::current_exe().expect("exécutable de test");
    let file = if name.contains('.') { name.to_string() } else { format!("{name}.exe") };
    // L'exécutable de test est rangé plus ou moins profondément selon la disposition du dossier `target` :
    // on remonte jusqu'au dossier du profil, qui contient `examples`.
    tests_exe
        .ancestors()
        .map(|dir| dir.join("examples").join(&file))
        .find(|path| path.exists())
        .unwrap_or_else(|| panic!("exemple absent : {file} (lancer `cargo test`, qui construit les exemples)"))
}

/// Un seul principal (un seul job object) pour tous les tests : comme dans le lecteur.
pub fn supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

pub fn spawn(mode: &str, extra: &[&str], peer: Peer, timeouts: Timeouts) -> Child {
    spawn_with(mode, extra, peer, timeouts, Policies::STRICT, None)
}

pub fn spawn_on(supervisor: &Supervisor, mode: &str, extra: &[&str], peer: Peer, timeouts: Timeouts) -> Child {
    launch(supervisor, mode, extra, peer, timeouts, Policies::STRICT, None)
}

pub fn spawn_with(
    mode: &str,
    extra: &[&str],
    peer: Peer,
    timeouts: Timeouts,
    policies: Policies,
    work_dir: Option<PathBuf>,
) -> Child {
    launch(supervisor(), mode, extra, peer, timeouts, policies, work_dir)
}

fn launch(
    supervisor: &Supervisor,
    mode: &str,
    extra: &[&str],
    peer: Peer,
    timeouts: Timeouts,
    policies: Policies,
    work_dir: Option<PathBuf>,
) -> Child {
    let role = if matches!(peer, Peer::Analyze | Peer::Subtitles) { "analyze" } else { "decode" };
    let mut args: Vec<String> = ["--mode", mode, "--role", role].map(String::from).to_vec();
    args.extend(extra.iter().map(|a| a.to_string()));
    let spec = ChildSpec { exe: example("fils_factice"), args, work_dir, policies, confinement: Default::default() };
    supervisor.spawn(&spec, peer, timeouts).expect("lancement du faux fils")
}

const WAIT: Duration = Duration::from_secs(15);

/// Attend le prochain message : il doit être de la famille `kind`, sinon le test échoue.
pub fn expect_message(child: &mut Child, kind: Kind) -> Message {
    match child.next_event(WAIT) {
        Some(Event::Message(msg)) if msg.kind() == kind => msg,
        Some(Event::Message(msg)) => panic!("{kind:?} attendu, reçu {msg:?}"),
        Some(Event::Failed(failure)) => panic!("{kind:?} attendu, le fils a échoué : {failure:?}"),
        None => panic!("{kind:?} attendu, rien reçu en {WAIT:?}"),
    }
}

/// Lit les événements jusqu'à la défaillance du fils ; renvoie les messages livrés avant elle.
pub fn collect_until_failed(child: &mut Child, limit: Duration) -> (Vec<Message>, Failure) {
    let mut messages = Vec::new();
    let end = std::time::Instant::now() + limit;
    while std::time::Instant::now() < end {
        match child.next_event(Duration::from_millis(200)) {
            Some(Event::Message(msg)) => messages.push(msg),
            Some(Event::Failed(failure)) => return (messages, failure),
            None => {}
        }
    }
    panic!("aucune défaillance en {limit:?} ; messages : {messages:?}");
}

/// Le processus `pid` est-il terminé ?
pub fn process_gone(pid: u32) -> bool {
    // SAFETY : ouverture d'une poignée de synchronisation sur un identifiant quelconque ; l'échec veut
    // dire que le processus n'existe plus. La poignée est fermée aussitôt.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let gone = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(handle);
        gone
    }
}
