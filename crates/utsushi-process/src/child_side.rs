//! Ce que chaque processus fils fait de son côté, dès le début de `main` : fermer la recherche de DLL
//! (C17), prendre possession de la poignée de fichier reçue du principal (C14) et, s'il le veut, lire les
//! politiques que le principal lui a posées à la création (C36).

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessMitigationPolicy, PROCESS_MITIGATION_POLICY, ProcessChildProcessPolicy,
    ProcessControlFlowGuardPolicy, ProcessImageLoadPolicy,
};

use crate::appcontainer::{AppContainerProfile, TokenInfo, inspect_process_token, token_matches_appcontainer_profile};
use crate::launch::Policies;
use crate::pipe::{DuplexPipeEnd, DuplexPipeReader, DuplexPipeWriter};

/// Limite la recherche des DLL chargées par un nom seul au dossier système (`System32`) : ni le dossier
/// de l'exécutable, ni le dossier de travail, ni le dossier du fichier ouvert (C17).
///
/// À appeler **en tout premier** dans `main` de chaque fils, avant tout chargement : une DLL déjà
/// chargée par recherche large reste chargée. Les chemins complets restent permis (pilotes graphiques).
pub fn restrict_dll_search() -> io::Result<()> {
    // SAFETY : drapeau de recherche valide, sans pointeur ; l'effet est global au processus.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.map_err(io::Error::from)
}

/// Le fichier a déjà été pris : une valeur de poignée n'a qu'un seul propriétaire.
static FILE_TAKEN: AtomicBool = AtomicBool::new(false);

/// Prend possession du fichier que le principal a dupliqué dans ce processus (`Child::open`) et dont il a
/// envoyé la valeur dans `Open` (C14). Le fils lit ensuite par cette poignée, jamais par un chemin.
///
/// La valeur vient du principal, qui est de confiance, mais une valeur fausse ne doit pas faire prendre
/// possession d'une poignée du fils par erreur : sont refusées une valeur qui ne tient pas dans une poignée,
/// une poignée invalide, une poignée qui n'est pas un fichier sur disque, l'entrée et la sortie standard
/// (les tubes du fils), et tout appel après un premier succès (une poignée ne se possède qu'une fois).
pub fn take_handed_file(value: u64) -> io::Result<File> {
    let refused = || io::Error::from(io::ErrorKind::InvalidInput);
    let raw = usize::try_from(value).map_err(|_| refused())?;
    let handle = raw as RawHandle;
    let standard = [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()];
    if raw == 0 || raw == usize::MAX || standard.contains(&handle) {
        return Err(refused());
    }
    // SAFETY : `GetFileType` n'a pas d'effet de bord et rend `FILE_TYPE_UNKNOWN` pour une valeur qui n'est pas une
    // poignée ouverte ; la poignée n'est ni lue ni fermée ici.
    if unsafe { GetFileType(HANDLE(handle)) } != FILE_TYPE_DISK {
        return Err(refused());
    }
    if FILE_TAKEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(refused());
    }
    // SAFETY : la valeur désigne une poignée de fichier ouverte de ce processus (vérifiée ci-dessus), que le
    // principal a dupliquée pour nous seuls ; le garde `FILE_TAKEN` assure qu'elle n'est confiée qu'une fois à
    // un `File`, qui la fermera.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Le tube duplex du canal de paquets v1 a déjà été pris : prise unique par processus.
static PIPE_TAKEN: AtomicBool = AtomicBool::new(false);

/// Prend possession d'une poignée de tube OS duplex (`FILE_TYPE_PIPE`, `FILE_FLAG_OVERLAPPED`)
/// transmise par le principal (`Child::open_pipe_duplex` ou `--packet-pipe`) et la sépare en
/// lecteur et écrivain utilisables concurremment sans interblocage.
pub fn take_handed_pipe_duplex(value: u64) -> io::Result<(DuplexPipeReader, DuplexPipeWriter)> {
    let refused = || io::Error::from(io::ErrorKind::InvalidInput);
    let raw = usize::try_from(value).map_err(|_| refused())?;
    let handle = raw as RawHandle;
    let standard = [io::stdin().as_raw_handle(), io::stdout().as_raw_handle(), io::stderr().as_raw_handle()];
    if raw == 0 || raw == usize::MAX || standard.contains(&handle) {
        return Err(refused());
    }
    // SAFETY : `GetFileType` n'a pas d'effet de bord et rend `FILE_TYPE_UNKNOWN` pour une poignée invalide.
    if unsafe { GetFileType(HANDLE(handle)) } != FILE_TYPE_PIPE {
        return Err(refused());
    }
    if PIPE_TAKEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return Err(refused());
    }
    // SAFETY : poignée de tube valide de ce processus, transmise pour nous seuls par le principal ;
    // `PIPE_TAKEN` garantit une prise de possession unique, fermée au `Drop`.
    let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
    DuplexPipeEnd::from_owned_pipe(owned).split()
}

/// Lit les informations de confinement AppContainer sur le jeton du processus courant (CD1).
pub fn current_token_info() -> io::Result<TokenInfo> {
    // SAFETY : `GetCurrentProcess` renvoie une pseudo-poignée toujours valide.
    inspect_process_token(unsafe { GetCurrentProcess() })
}

/// Vérifie sur le jeton Windows du processus courant (imposé par le noyau, jamais autodéclaré)
/// qu'il tourne dans l'AppContainer exact `profile`, sans capacité et à intégrité basse (`0x1000`).
pub fn is_confined_in_profile(profile: &AppContainerProfile) -> io::Result<bool> {
    // SAFETY : `GetCurrentProcess` renvoie une pseudo-poignée toujours valide.
    token_matches_appcontainer_profile(unsafe { GetCurrentProcess() }, profile)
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

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::windows::io::IntoRawHandle;

    use super::*;

    #[test]
    fn values_that_are_not_open_files_are_refused() {
        for value in [0, 1, 0x7777_7770, u64::from(u32::MAX), u64::MAX] {
            let error = take_handed_file(value).expect_err("valeur refusée");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{value:#x}");
        }
    }

    #[test]
    fn a_standard_handle_is_never_taken() {
        let stdout = io::stdout().as_raw_handle() as usize as u64;
        assert!(take_handed_file(stdout).is_err());
    }

    // Un seul test réussit une prise : le garde est celui du processus de test.
    #[test]
    fn a_real_file_is_taken_once_and_read_through_the_handle() {
        let path = std::env::temp_dir().join(format!("utsushi-take-handed-{}.bin", std::process::id()));
        std::fs::write(&path, b"abc").expect("fichier de test");
        let value = File::open(&path).expect("ouverture").into_raw_handle() as usize as u64;

        let mut file = take_handed_file(value).expect("poignée de fichier");
        let mut text = String::new();
        file.read_to_string(&mut text).expect("lecture par la poignée");
        assert_eq!(text, "abc");
        // Une valeur de poignée n'a qu'un propriétaire : une seconde prise est refusée.
        assert!(take_handed_file(value).is_err());

        drop(file);
        let _ = std::fs::remove_file(&path);
    }
}
