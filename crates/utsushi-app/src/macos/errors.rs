//! Ce que macOS dit d'une ouverture ou d'un lancement raté, traduit pour l'utilisateur. Le reste est dans `map`.

use std::io;

use utsushi_process::SpawnError;
use utsushi_ui::ErrorKind;

/// Pourquoi un processus fils n'a pas pu démarrer (CM6).
pub(super) fn kind_of_spawn(error: &SpawnError) -> ErrorKind {
    match error {
        SpawnError::FileRefused | SpawnError::FileNotSent => ErrorKind::OpenFailed,
        SpawnError::InvalidExecutable
        | SpawnError::LaunchFailed { .. }
        | SpawnError::ReaperLost
        | SpawnError::ConfinementFailed
        | SpawnError::NotReady
        | SpawnError::ConfinementNotProven(_) => ErrorKind::DecoderStopped,
    }
}

/// Ouverture du fichier par le principal (C11). Un refus vient des droits du fichier ou de « Fichiers et dossiers » dans les
/// réglages de confidentialité.
pub(super) fn kind_of_io(error: &io::Error) -> ErrorKind {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => ErrorKind::Missing,
        io::ErrorKind::PermissionDenied => ErrorKind::Denied,
        _ => ErrorKind::OpenFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chaque_refus_du_systeme_a_son_erreur() {
        // ENOENT, ENOTDIR, EACCES, EPERM, EIO.
        let kinds = [2, 20, 13, 1, 5].map(|code| kind_of_io(&io::Error::from_raw_os_error(code)));
        let expected =
            [ErrorKind::Missing, ErrorKind::Missing, ErrorKind::Denied, ErrorKind::Denied, ErrorKind::OpenFailed];
        assert_eq!(kinds, expected);
        assert_eq!(kind_of_spawn(&SpawnError::ConfinementFailed), ErrorKind::DecoderStopped);
    }
}
