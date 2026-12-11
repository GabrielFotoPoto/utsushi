//! Ce que chaque processus fils fait de son côté, dès le début de `main` : fermer la recherche de DLL
//! (C17) et, s'il le veut, lire les politiques que le principal lui a posées à la création (C36).

use std::io;

use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, PROCESS_MITIGATION_POLICY, ProcessChildProcessPolicy,
    ProcessControlFlowGuardPolicy, ProcessImageLoadPolicy,
};

use crate::launch::Policies;

/// Limite la recherche des DLL chargées par un nom seul au dossier système (`System32`) : ni le dossier
/// de l'exécutable, ni le dossier de travail, ni le dossier du fichier ouvert (C17).
///
/// À appeler **en tout premier** dans `main` de chaque fils, avant tout chargement : une DLL déjà
/// chargée par recherche large reste chargée. Les chemins complets restent permis (pilotes graphiques).
pub fn restrict_dll_search() -> io::Result<()> {
    // SAFETY : drapeau de recherche valide, sans pointeur ; l'effet est global au processus.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(io::Error::from)
}

/// Les politiques d'atténuation réellement actives dans le processus courant (C36). Un fils peut s'en
/// servir pour refuser de démarrer si le principal ne les a pas posées.
pub fn current_policies() -> io::Result<Policies> {
    Ok(Policies {
        no_child_process: policy_flags(ProcessChildProcessPolicy)? & 1 != 0,
        no_remote_images: policy_flags(ProcessImageLoadPolicy)? & 1 != 0,
        control_flow_guard: policy_flags(ProcessControlFlowGuardPolicy)? & 1 != 0,
    })
}

/// Le premier mot (bit 0 : l'activation) de la structure de politique demandée.
fn policy_flags(policy: PROCESS_MITIGATION_POLICY) -> io::Result<u32> {
    let mut flags = 0u32;
    // SAFETY : les trois structures lues ici tiennent dans un seul `DWORD` (`Flags`) ; le tampon est
    // celui d'un `u32` et sa taille est passée.
    unsafe { GetProcessMitigationPolicy(GetCurrentProcess(), policy, (&raw mut flags).cast(), size_of::<u32>()) }
        .map_err(io::Error::from)?;
    Ok(flags)
}
