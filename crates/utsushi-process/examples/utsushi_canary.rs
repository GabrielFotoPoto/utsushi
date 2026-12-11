//! DLL canari du critère C17 (test uniquement, jamais livrée).
//!
//! Si un processus la charge, son `DllMain` écrit un fichier témoin dans son dossier de travail. Le test
//! la copie sous le nom `utsushi-canary.dll` à côté du fichier ouvert et vérifie, après `LoadLibrary` par
//! nom seul, que le fichier témoin n'existe pas quand la recherche de DLL est restreinte.
#![allow(unsafe_code)]

use std::ffi::c_void;

const DLL_PROCESS_ATTACH: u32 = 1;

/// Nom du fichier témoin, relatif au dossier de travail du processus qui charge la DLL.
const WITNESS: &str = "utsushi-canary-temoin.txt";

/// # Safety
/// Point d'entrée appelé par le chargeur de Windows avec ses propres arguments.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(_module: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        let _ = std::fs::write(WITNESS, b"charge");
    }
    1
}
