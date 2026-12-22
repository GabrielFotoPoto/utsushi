//! Instantané des processus Windows et arbre par PID, filtrés par date de création (lot recette, #296).
#![allow(unsafe_code)]

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// Processus de l'instantané avec sa date de création (FILETIME, unités de 100 ns).
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub exe: String,
    /// Date de création (FILETIME, unités de 100 ns) ; `None` si elle est illisible (accès refusé).
    pub created: Option<u64>,
}

pub fn processes() -> Vec<Proc> {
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

pub fn open_for_query(pid: u32) -> Option<HANDLE> {
    // SAFETY : ouverture en lecture seule d'un processus ; la poignée est refermée par l'appelant.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok() }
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

/// Un processus créé avant son parent présumé n'est pas son fils : Windows réutilise les PID. Une date illisible
/// ne prouve rien, donc le processus est gardé (C18 ne doit jamais cacher un socket).
fn born_after_parent(child: &Proc, parent: &Proc) -> bool {
    match (child.created, parent.created) {
        (Some(child_at), Some(parent_at)) => child_at >= parent_at,
        _ => true,
    }
}

/// Le processus `root` et tous ses descendants, d'après une liste déjà lue.
pub fn tree_of(all: &[Proc], root: u32) -> Vec<Proc> {
    let top = all.iter().find(|p| p.pid == root).cloned();
    // `root` peut avoir quitté l'instantané (le processus est mort) : on cherche alors ses fils présumés avec une
    // date inconnue, comme pour une date illisible, pour ne jamais cacher un socket (C18).
    let mut found: Vec<Proc> = top.iter().cloned().collect();
    let mut frontier = vec![top.unwrap_or(Proc { pid: root, parent: 0, exe: String::new(), created: None })];
    while let Some(parent) = frontier.pop() {
        for child in all.iter().filter(|p| p.parent == parent.pid && p.pid != root) {
            if found.iter().any(|p| p.pid == child.pid) || !born_after_parent(child, &parent) {
                continue;
            }
            found.push(child.clone());
            frontier.push(child.clone());
        }
    }
    found
}

/// L'arbre de `root` lu sur le système.
pub fn tree(root: u32) -> Vec<Proc> {
    tree_of(&processes(), root)
}

/// Fils directs de `root` d'après une liste déjà lue ; échoue si l'instantané est vide ou si `root` y manque.
pub fn direct_children_of(all: &[Proc], root: u32) -> Result<Vec<Proc>, String> {
    if all.is_empty() {
        return Err("instantané des processus vide ou illisible".to_owned());
    }
    let top = all
        .iter()
        .find(|p| p.pid == root)
        .ok_or_else(|| "processus courant absent de l'instantané des processus".to_owned())?;
    Ok(all.iter().filter(|p| p.parent == root && p.pid != root && born_after_parent(p, top)).cloned().collect())
}

/// Fils directs du processus courant, `(pid, nom_exe_lowercase)`.
pub fn direct_children() -> Vec<(u32, String)> {
    let me = std::process::id();
    direct_children_of(&processes(), me)
        .unwrap_or_else(|err| panic!("{err}"))
        .into_iter()
        .map(|p| (p.pid, p.exe))
        .collect()
}
