//! Processus principal du spike : ouvre le fichier en lecture, duplique la poignee vers le fils
//! (lecture seule, sans heritage) et lui transmet seulement la valeur numerique de cette poignee.
use crate::{appcontainer, flag, opt, Res};
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::process::{Command, Stdio};
use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS, HANDLE};
use windows::Win32::System::Threading::GetCurrentProcess;

/// Droits donnes au fils : lire les donnees et les attributs (taille), attendre. Ni ecriture ni lecture des droits.
const FILE_READ_DATA: u32 = 0x0001;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;

pub fn icacls(args: &[&str]) -> Res<()> {
    let out = Command::new("icacls").args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("icacls {args:?} : {}", String::from_utf8_lossy(&out.stdout)).into())
    }
}

/// Duplique la poignee de `file` dans `process` en lecture seule (sans heritage) ; renvoie sa valeur dans ce processus.
pub fn dup_read_only(file: &std::fs::File, process: HANDLE) -> windows::core::Result<usize> {
    let mut dup = HANDLE::default();
    // SAFETY : la poignee du fichier et `process` (avec PROCESS_DUP_HANDLE) sont valides ; `dup` est local.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(file.as_raw_handle()),
            process,
            &mut dup,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )?;
    }
    Ok(dup.0 as usize)
}

/// `run --file F --mode handle|path [--hw 0|1] [--seeks N] [--reopen] [--hint] [--deny] [--ac]`
pub fn run(args: &[String]) -> Res<()> {
    let path = opt(args, "--file").ok_or("--file")?;
    let mode = opt(args, "--mode").unwrap_or("handle");
    let file = std::fs::File::open(path)?;

    // --deny : apres l'ouverture, plus aucun droit de lecture par chemin pour l'utilisateur courant.
    // Une poignee deja ouverte garde son droit : c'est tout l'objet du test.
    let user = format!("{}\\{}", std::env::var("USERDOMAIN")?, std::env::var("USERNAME")?);
    let deny = flag(args, "--deny");
    if deny {
        icacls(&[path, "/deny", &format!("{user}:(RD)")])?;
        println!("path_open_after_deny={}", if std::fs::File::open(path).is_err() { "refuse" } else { "AUTORISE" });
    }

    let mut child_args: Vec<String> = vec!["--mode".into(), mode.into()];
    for name in ["--hw", "--seeks"] {
        if let Some(v) = opt(args, name) {
            child_args.extend([name.to_string(), v.to_string()]);
        }
    }
    for name in ["--reopen", "--hint"] {
        if flag(args, name) {
            child_args.push(name.to_string());
        }
    }

    let result = if flag(args, "--ac") {
        // Copie de l'executable dans un dossier dedie : l'ACL de l'AppContainer ne vise que lui.
        let exe = std::env::current_exe()?;
        let dir = exe.with_file_name("ac");
        std::fs::create_dir_all(&dir)?;
        let copy = dir.join("child.exe");
        std::fs::copy(&exe, &copy)?;
        println!("container=AppContainer sans capacite");
        child_args.extend(["--probe".to_string(), format!("\"{}\"", std::fs::canonicalize(path)?.display())]);
        appcontainer::run_child(&copy, &child_args, &file)
    } else {
        let mut cmd = Command::new(std::env::current_exe()?);
        let mut child = cmd.arg("child").args(&child_args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        // `std` detient la poignee du fils avec PROCESS_ALL_ACCESS, donc PROCESS_DUP_HANDLE.
        let value = if mode == "handle" {
            dup_read_only(&file, HANDLE(child.as_raw_handle()))?.to_string()
        } else {
            path.to_string()
        };
        writeln!(child.stdin.take().ok_or("stdin")?, "{value}")?;
        let out = child.wait_with_output()?;
        Ok((String::from_utf8_lossy(&out.stdout).into_owned(), out.status.code().unwrap_or(-1) as u32))
    };

    if deny {
        icacls(&[path, "/remove:d", &user])?;
    }
    let (out, code) = result?;
    print!("{out}");
    println!("child_exit={code}");
    if code == 0 {
        Ok(())
    } else {
        Err("le fils a echoue".into())
    }
}
