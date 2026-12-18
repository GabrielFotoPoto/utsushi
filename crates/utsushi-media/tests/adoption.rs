//! L'adoption de la poignée de fichier par le décodeur passe par `utsushi_process::child_side::take_handed_file`
//! (un seul point de vérité) : elle refuse l'entrée, la sortie et l'erreur standard, même quand elles sont des
//! fichiers sur disque, et n'adopte qu'une fois par processus.
//!
//! Un seul test dans ce fichier : il redirige les poignées standard du processus de test (effet global) et le
//! garde « une seule adoption » est celui du processus.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::os::windows::io::{AsRawHandle, IntoRawHandle};

use utsushi_ipc::ErrorCode;
use utsushi_media::handle_stream::OwnedFile;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};

/// GIVEN une poignée standard qui est un fichier sur disque WHEN le décodeur l'adopte THEN refus (`OpenFailed`) ;
/// GIVEN un vrai fichier WHEN il est adopté une première fois THEN il se lit ; GIVEN une seconde adoption THEN refus.
#[test]
fn given_standard_handles_and_a_second_adoption_when_adopted_then_refused() {
    let path = std::env::temp_dir().join(format!("utsushi-media-adoption-{}.bin", std::process::id()));
    std::fs::write(&path, b"abc").unwrap();
    for std_handle in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let file = std::fs::File::open(&path).unwrap();
        let value = file.as_raw_handle();
        // SAFETY : la poignée du fichier reste ouverte jusqu'à la fin de l'itération ; la poignée standard est rendue
        // à une valeur invalide après le test (le processus de test n'écrit rien pendant ce temps).
        unsafe { SetStdHandle(std_handle, HANDLE(value)).unwrap() };
        let refused = OwnedFile::adopt(value as usize as u64).expect_err("poignée standard refusée");
        assert_eq!(refused.code, ErrorCode::OpenFailed, "{std_handle:?}");
        // SAFETY : on détache la poignée standard avant de fermer le fichier.
        unsafe { SetStdHandle(std_handle, HANDLE::default()).unwrap() };
        drop(file);
    }

    let value = std::fs::File::open(&path).unwrap().into_raw_handle() as usize as u64;
    let first = OwnedFile::adopt(value).expect("fichier adopté une fois");
    assert_eq!(first.size().unwrap(), 3);
    let mut buffer = [0u8; 3];
    assert_eq!(first.read_at(0, &mut buffer).unwrap(), 3);
    assert_eq!(&buffer, b"abc");
    assert_eq!(OwnedFile::adopt(value).expect_err("seconde adoption refusée").code, ErrorCode::OpenFailed);
    drop(first);
    let _ = std::fs::remove_file(&path);
}
