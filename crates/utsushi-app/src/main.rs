//! Processus principal d'Utsushi : `utsushi.exe [--fullscreen] [--new-window] [--] [fichier]` (C42).
//!
//! Version livrée : application fenêtrée (aucune console qui clignote). Une ligne de commande invalide affiche
//! l'usage sur la sortie d'erreur (ou une boîte de message si le lancement n'a pas de console), sort avec le code 2,
//! n'ouvre aucune fenêtre, et n'écrit jamais le chemin reçu.
//!
//! Instance unique (2.2) : un second lancement transmet sa commande à l'instance ouverte par un tube nommé local, puis
//! sort avec le code 0 ; `--new-window` démarre une instance indépendante.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use utsushi_app::app::{open_data, run_with_channel};
    use utsushi_app::single::{Acquired, Channel, Notice};
    use utsushi_ui::cmdline;

    let command = match cmdline::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            report(&error.to_string());
            return ExitCode::from(u8::try_from(cmdline::USAGE_EXIT_CODE).unwrap_or(2));
        }
    };
    // Instance unique (2.2) : joindre l'instance ouverte et sortir, ou en devenir une, ou démarrer seul. `--new-window`
    // n'utilise pas le canal. Sans identité de compte lisible, pas de canal.
    let acquired = match Channel::for_current_user() {
        Ok(channel) => channel.acquire(&command),
        Err(_) => Acquired::Alone(Some(Notice::PipeRefused)),
    };
    let (listener, notice) = match acquired {
        Acquired::Joined => return ExitCode::SUCCESS,
        Acquired::NoAnswer => {
            report(utsushi_app::single::NO_ANSWER_MESSAGE);
            return ExitCode::from(3);
        }
        Acquired::Primary(listener) => (Some(listener), None),
        Acquired::Alone(notice) => (None, notice),
    };
    let mut data = open_data();
    if let Some(notice) = notice {
        data.instance_notice(notice);
    }
    match run_with_channel(command, data, listener) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&format!("Utsushi : {error}"));
            ExitCode::from(1)
        }
    }
}

/// Écrit le message sur la sortie d'erreur si elle existe (lancement depuis un terminal, ou redirection), sinon dans
/// une boîte de message : une application fenêtrée n'a pas de console.
#[cfg(windows)]
#[allow(unsafe_code)]
fn report(message: &str) {
    use std::io::Write;
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE};
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;

    // SAFETY : appels système sans pointeur de notre côté ; la boîte de message copie ses textes.
    unsafe {
        let has_stderr = GetStdHandle(STD_ERROR_HANDLE).is_ok_and(|h| !h.is_invalid() && !h.0.is_null());
        if has_stderr || AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            let _ = writeln!(std::io::stderr(), "{message}");
        } else {
            let _ = MessageBoxW(None, &HSTRING::from(message), &HSTRING::from("Utsushi"), MB_OK | MB_ICONERROR);
        }
    }
}

/// Sans instance unique (sous-lot M.11) : chaque lancement ouvre sa fenêtre.
#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use utsushi_ui::cmdline;

    let command = match cmdline::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(u8::try_from(cmdline::USAGE_EXIT_CODE).unwrap_or(2));
        }
    };
    match utsushi_app::macos::app::run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Utsushi : {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    println!("Utsushi {} : Windows et macOS seulement dans cette version.", env!("CARGO_PKG_VERSION"));
}
