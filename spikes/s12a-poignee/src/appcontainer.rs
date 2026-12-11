//! Variante `--ac` du principal : le fils est lance dans un AppContainer **sans aucune capacite** (ni
//! reseau, ni systeme de fichiers hors ce que l'ACL du dossier de l'executable lui accorde) et ne
//! recoit que deux poignees heritees (liste explicite) : les deux extremites de tube vers le principal.
//! C'est une repetition de 1.3 et du lot 2 : jetable, mais le code de lancement est ce qu'il faudra ecrire.
use crate::parent::dup_read_only;
use crate::Res;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{FromRawHandle, RawHandle};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, HLOCAL,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{FreeSid, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::*;

const PROFILE: &str = "utsushi.spike.s12a";

fn pipe() -> windows::core::Result<(HANDLE, HANDLE)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY : sorties locales ; `sa` vit pendant l'appel.
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 0)? };
    Ok((r, w))
}

/// L'extremite gardee par le principal ne doit pas etre heritee.
fn keep_private(h: HANDLE) -> windows::core::Result<()> {
    // SAFETY : poignee valide que nous venons de creer.
    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
}

/// Lance `exe` en AppContainer sans capacite, lui transmet la poignee de `file` (lecture seule) et renvoie
/// `(sortie standard du fils, code de sortie)`.
pub fn run_child(exe: &std::path::Path, child_args: &[String], file: &File) -> Res<(String, u32)> {
    // SAFETY (tout le bloc) : API Win32 de creation de processus ; chaque tampon (liste d'attributs, ligne de
    // commande, SID) vit jusqu'apres `CreateProcessW`, et chaque poignee ouverte ici est fermee ou confiee a `File`.
    unsafe {
        let name = HSTRING::from(PROFILE);
        let sid = match CreateAppContainerProfile(&name, &name, &name, None) {
            Ok(sid) => sid,
            Err(_) => DeriveAppContainerSidFromAppContainerName(&name)?,
        };
        let mut sid_text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut sid_text)?;
        let sid_text_owned = sid_text.to_string()?;
        LocalFree(Some(HLOCAL(sid_text.0.cast())));
        // L'AppContainer doit pouvoir lire et executer l'executable (et lui seul : dossier dedie).
        let dir = exe.parent().ok_or("dossier de l executable")?;
        crate::parent::icacls(&[&dir.to_string_lossy(), "/grant", &format!("*{sid_text_owned}:(OI)(CI)(RX)")])?;

        let (stdin_r, stdin_w) = pipe()?;
        let (stdout_r, stdout_w) = pipe()?;
        keep_private(stdin_w)?;
        keep_private(stdout_r)?;

        // Liste d'attributs : capacites de securite (AppContainer) + liste explicite des poignees heritees.
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
        let mut storage = vec![0u8; size];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 2, None, &mut size)?;
        let caps = SECURITY_CAPABILITIES { AppContainerSid: sid, ..Default::default() };
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            Some((&raw const caps).cast::<c_void>()),
            std::mem::size_of::<SECURITY_CAPABILITIES>(),
            None,
            None,
        )?;
        let inherited = [stdin_r, stdout_w];
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherited.as_ptr().cast::<c_void>()),
            std::mem::size_of_val(&inherited),
            None,
            None,
        )?;

        let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = stdin_r;
        si.StartupInfo.hStdOutput = stdout_w;
        si.StartupInfo.hStdError = stdout_w;
        let mut line: Vec<u16> =
            format!("\"{}\" child {}", exe.display(), child_args.join(" ")).encode_utf16().collect();
        line.push(0);
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT,
            None,
            &HSTRING::from(dir.as_os_str()),
            &si.StartupInfo,
            &mut pi,
        )?;
        DeleteProcThreadAttributeList(list);
        FreeSid(sid);
        CloseHandle(stdin_r)?;
        CloseHandle(stdout_w)?;
        CloseHandle(pi.hThread)?;

        let value = dup_read_only(file, pi.hProcess)?;
        let mut to_child = File::from_raw_handle(stdin_w.0 as RawHandle);
        writeln!(to_child, "{value}")?;
        drop(to_child);
        let mut from_child = File::from_raw_handle(stdout_r.0 as RawHandle);
        let mut out = String::new();
        from_child.read_to_string(&mut out)?;
        WaitForSingleObject(pi.hProcess, 60_000);
        let mut code = 0u32;
        GetExitCodeProcess(pi.hProcess, &mut code)?;
        CloseHandle(pi.hProcess)?;
        let _ = DeleteAppContainerProfile(&name);
        Ok((out, code))
    }
}
