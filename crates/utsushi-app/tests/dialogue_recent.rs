//! C26 de bout en bout : choisir un fichier dans le dialogue d'ouverture du lecteur n'alimente pas la liste
//! « Documents récents » de Windows (dossier `Recent` du profil), alors que le même dialogue sans `FOS_DONTADDTORECENT`
//! l'alimente (témoin : sans lui, ce test pourrait réussir sans rien prouver).
//!
//! Le test pilote **sa propre** fenêtre de dialogue (messages envoyés à une fenêtre de ce processus, jamais d'entrée
//! globale) et la masque dès qu'elle apparaît. Il est `#[ignore]` : il touche au dossier `Recent` de l'utilisateur (un
//! fichier fictif nommé `ZZ-TEST-...` y est cherché, et le raccourci du témoin, s'il apparaît, est supprimé) et il
//! exige une session Windows interactive. Lancé par `scripts/verify.ps1`.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, SendMessageW,
    ShowWindow, WM_SETTEXT,
};
use windows::core::BOOL;
use windows::core::HSTRING;

const BM_CLICK: u32 = 0x00F5;

fn class_of(hwnd: HWND) -> String {
    let mut buffer = [0u16; 128];
    // SAFETY : tampon local, fenêtre de ce processus.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(len).unwrap_or(0)])
}

/// Les fenêtres de premier niveau de ce processus, visibles, dont la classe est celle d'un dialogue.
fn own_dialogs() -> Vec<HWND> {
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut pid = 0u32;
        // SAFETY : `found` est le pointeur sur le `Vec` de l'appelant, vivant pendant l'énumération.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() && class_of(hwnd) == "#32770" {
                (*(found.0 as *mut Vec<HWND>)).push(hwnd);
            }
        }
        BOOL(1)
    }
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY : le rappel ne touche que `found`, qui survit à l'appel.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(std::ptr::from_mut(&mut found) as isize)) };
    found
}

/// Premier descendant de la classe donnée.
fn descendant(parent: HWND, class: &str) -> Option<HWND> {
    struct Search<'a> {
        class: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, search: LPARAM) -> BOOL {
        // SAFETY : `search` pointe sur le `Search` de l'appelant.
        let search = unsafe { &mut *(search.0 as *mut Search<'_>) };
        if search.found.is_none() && class_of(hwnd) == search.class {
            search.found = Some(hwnd);
        }
        BOOL(i32::from(search.found.is_none()))
    }
    let mut search = Search { class, found: None };
    // SAFETY : le rappel ne touche que `search`, qui survit à l'appel.
    let _ = unsafe { EnumChildWindows(Some(parent), Some(each), LPARAM(std::ptr::from_mut(&mut search) as isize)) };
    search.found
}

/// Le dialogue ouvert par `show`, piloté jusqu'à son terme : le nom du fichier est saisi puis « Ouvrir » est cliqué.
fn drive_dialog(path: &Path, show: impl FnOnce() -> Option<PathBuf> + Send + 'static) -> Option<PathBuf> {
    let worker = std::thread::spawn(show);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut driven = false;
    while Instant::now() < deadline && !worker.is_finished() {
        if !driven && let Some(&dialog) = own_dialogs().first() {
            // SAFETY : fenêtre de ce processus ; les messages sont traités par le fil du dialogue.
            unsafe {
                let _ = ShowWindow(dialog, SW_HIDE);
                if let Some(edit) = descendant(dialog, "Edit") {
                    let text = HSTRING::from(path.as_os_str());
                    SendMessageW(edit, WM_SETTEXT, Some(WPARAM(0)), Some(LPARAM(text.as_ptr() as isize)));
                    if let Some(open) = descendant(dialog, "Button") {
                        SendMessageW(open, BM_CLICK, Some(WPARAM(0)), Some(LPARAM(0)));
                        driven = true;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    worker.join().expect("fil du dialogue")
}

/// Le dialogue **sans** `FOS_DONTADDTORECENT` : le témoin.
fn unprotected_pick() -> Option<PathBuf> {
    // SAFETY : COM initialisé pour ce fil ; objets locaux ; chaîne rendue par le système copiée puis libérée.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(windows::Win32::UI::Shell::FILEOPENDIALOGOPTIONS(
                options.0 | FOS_FORCEFILESYSTEM.0 | FOS_FILEMUSTEXIST.0 | FOS_PATHMUSTEXIST.0,
            ))
            .ok()?;
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast_const().cast()));
        Some(path)
    }
}

/// Le même fichier, sous le nom court (`UTILIS~1`) ou long du dossier du profil.
fn same_file(picked: Option<PathBuf>, expected: &Path) -> bool {
    picked.and_then(|p| std::fs::canonicalize(p).ok()) == std::fs::canonicalize(expected).ok()
}

/// Le réglage Windows « Afficher les fichiers récemment utilisés » (`Start_TrackDocs`). Coupé, aucun dialogue
/// n'alimente `Recent` : le témoin ne peut pas réussir et le test ne prouverait rien.
fn windows_tracks_recent_documents() -> bool {
    let output = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "/v", "Start_TrackDocs"])
        .output();
    // Absent : valeur par défaut de Windows, le suivi est actif.
    output.map_or(true, |out| !String::from_utf8_lossy(&out.stdout).contains("0x0"))
}

fn recent_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").expect("APPDATA")).join(r"Microsoft\Windows\Recent")
}

fn entries_with(marker: &str) -> Vec<PathBuf> {
    std::fs::read_dir(recent_dir())
        .map(|dir| {
            dir.flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().contains(marker)))
                .collect()
        })
        .unwrap_or_default()
}

fn wait_for_entry(marker: &str, limit: Duration) -> Vec<PathBuf> {
    let deadline = Instant::now() + limit;
    loop {
        let found = entries_with(marker);
        if !found.is_empty() || Instant::now() >= deadline {
            return found;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn fictitious_file(tag: &str) -> (PathBuf, String) {
    let marker = format!("ZZ-TEST-c26-{tag}-{}", std::process::id());
    let dir = std::env::temp_dir().join(format!("utsushi-c26-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dossier");
    let file = dir.join(format!("{marker}.mp4"));
    std::fs::write(&file, b"fictif").expect("fichier");
    (file, marker)
}

#[test]
#[ignore = "touche au dossier Recent de l'utilisateur et exige une session interactive : scripts/verify.ps1"]
fn given_a_file_picked_in_the_player_dialog_then_the_windows_recent_documents_list_is_unchanged() {
    if !windows_tracks_recent_documents() {
        eprintln!(
            "NON VÉRIFIÉ : le suivi des documents récents est coupé sur ce poste (Start_TrackDocs = 0), le témoin              ne peut pas alimenter `Recent` ; activer « Afficher les fichiers récemment utilisés » (Paramètres,              Personnalisation, Démarrer) pour éprouver C26 de bout en bout."
        );
        return;
    }
    let (file, marker) = fictitious_file("lecteur");
    assert!(entries_with(&marker).is_empty(), "état de départ propre");

    // Le témoin d'abord : le dialogue ordinaire doit alimenter la liste, sinon le test ne prouverait rien.
    let (control_file, control_marker) = fictitious_file("temoin");
    let picked = drive_dialog(&control_file, unprotected_pick);
    assert!(same_file(picked, &control_file), "le témoin a choisi le fichier fictif");
    let control_entries = wait_for_entry(&control_marker, Duration::from_secs(5));
    assert!(!control_entries.is_empty(), "le témoin devrait alimenter « Documents récents » : le test est vide");
    for entry in &control_entries {
        let _ = std::fs::remove_file(entry); // le raccourci fictif que le témoin vient de créer
    }

    // Le dialogue du lecteur : rien ne doit apparaître.
    let picked = drive_dialog(&file, || {
        let names = utsushi_app::dialog::FilterNames { videos: "Videos".into(), all_files: "All".into() };
        utsushi_app::dialog::pick_file(None, &names).expect("dialogue")
    });
    assert!(same_file(picked, &file), "le dialogue du lecteur a choisi le fichier fictif");
    let entries = wait_for_entry(&marker, Duration::from_secs(5));
    assert!(entries.is_empty(), "C26 : le dialogue a alimenté « Documents récents » : {entries:?}");

    let _ = std::fs::remove_dir_all(file.parent().expect("dossier"));
}
