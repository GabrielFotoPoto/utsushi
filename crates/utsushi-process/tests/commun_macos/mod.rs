//! Aides des tests macOS : dossier temporaire, faucheur, faux fils.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use utsushi_process::{ChildRole, Launcher};

/// Dossier temporaire propre à un test, supprimé à la fin.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        // Nom court : un chemin de socket locale tient dans 104 octets.
        let dir = std::env::temp_dir().join(format!("utsu-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        Scratch(dir)
    }

    pub fn write(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, b"ZZ-TEST contenu fictif\n").expect("fichier temporaire");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn launcher() -> Launcher {
    Launcher::start(Path::new(env!("CARGO_BIN_EXE_utsushi-reaper"))).expect("faucheur")
}

pub fn fake_child() -> PathBuf {
    let tests_exe = std::env::current_exe().expect("exécutable de test");
    tests_exe
        .ancestors()
        .map(|dir| dir.join("examples/fils_factice_macos"))
        .find(|path| path.exists())
        .expect("exemple absent (lancer `cargo test`, qui construit les exemples)")
}

pub fn reaper_exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_utsushi-reaper"))
}

pub fn role_name(role: ChildRole) -> &'static str {
    match role {
        ChildRole::Analyze => "analyze",
        ChildRole::Decode => "decode",
        ChildRole::Audio => "audio",
        ChildRole::Subtitles => "subtitles",
    }
}

/// Le processus tourne-t-il encore ? Un zombie, ou un processus tué que le noyau finit de démonter, ne compte pas.
pub fn is_running(pid: i32) -> bool {
    status(pid).is_some_and(|status| status != libc::SZOMB)
}

/// Le processus est-il suspendu (SIGSTOP) ?
pub fn is_suspended(pid: i32) -> bool {
    status(pid) == Some(libc::SSTOP)
}

fn status(pid: i32) -> Option<u32> {
    /// `PROC_FLAG_INEXIT` de `<sys/proc_info.h>`, absent de la crate `libc`.
    const IN_EXIT: u32 = 4;
    // SAFETY : structure de sortie possédée, de la taille annoncée.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        let read = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
        (read == size && info.pbi_flags & IN_EXIT == 0).then_some(info.pbi_status)
    }
}
