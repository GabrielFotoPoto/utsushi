//! Faux principal du critère C34 : lance deux fils inactifs dans son job object, écrit leurs
//! identifiants sur sa sortie, puis attend. Le test le tue brutalement et vérifie que les fils meurent.
//! Windows seulement : hors Windows, `main` ne fait rien (la construction de l'espace de travail reste verte).

#[cfg(windows)]
use std::io::Write;
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use utsushi_ipc::Peer;
#[cfg(windows)]
use utsushi_process::{ChildSpec, Policies, Supervisor, Timeouts};

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let exe = std::env::current_exe().expect("exe").with_file_name("fils_factice.exe");
    let supervisor = Supervisor::new().expect("job");
    let spec = ChildSpec {
        exe,
        args: vec!["--mode".into(), "idle".into(), "--role".into(), "decode".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Default::default(),
    };
    let first = supervisor.spawn(&spec, Peer::Decode, Timeouts::default()).expect("fils 1");
    let second = supervisor.spawn(&spec, Peer::Decode, Timeouts::default()).expect("fils 2");
    println!("{} {}", first.pid(), second.pid());
    std::io::stdout().flush().expect("flush");
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
