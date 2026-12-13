//! « Ouvrir l'emplacement » : l'Explorateur s'ouvre sur le dossier du fichier, fichier sélectionné (sous-lot 2.4, C83).
//!
//! Par l'API du shell (`SHParseDisplayName` puis `SHOpenFolderAndSelectItems`) : le chemin devient un identifiant
//! d'élément du shell, **jamais** une ligne de commande. Lancer `explorer.exe /select,<chemin>` ferait lire le nom du
//! fichier (espaces, `&`, guillemets, virgules) par un analyseur de ligne de commande : c'est la voie d'injection
//! écartée par le cadrage. L'Explorateur ne garde aucune trace du fichier dans « Documents récents ». Règle C29 : le
//! chemin n'est jamais écrit dans une erreur.
#![allow(unsafe_code)]

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use utsushi_ui::ErrorKind;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName};
use windows::core::PCWSTR;

/// Pourquoi l'Explorateur n'a pas pu montrer le fichier (jamais avec un chemin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationError {
    /// Le fichier n'existe plus.
    Missing,
    /// Le système n'a pas pu l'ouvrir.
    Failed,
}

impl LocationError {
    /// L'erreur lisible qui l'annonce (C83, C11).
    pub fn kind(self) -> ErrorKind {
        match self {
            LocationError::Missing => ErrorKind::Missing,
            LocationError::Failed => ErrorKind::LocationFailed,
        }
    }
}

/// Un identifiant d'élément du shell, libéré à la fin de sa vie.
struct ItemId(*mut ITEMIDLIST);

impl Drop for ItemId {
    fn drop(&mut self) {
        // SAFETY : identifiant alloué par `SHParseDisplayName` (allocateur COM), libéré une seule fois.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

/// Le chemin lu par le shell comme un élément du système de fichiers, sans passer par une ligne de commande.
fn item_id(path: &Path) -> Result<ItemId, LocationError> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // Un nom qui contient un zéro serait coupé par le système : refusé plutôt que lu de travers.
    if wide[..wide.len() - 1].contains(&0) {
        return Err(LocationError::Failed);
    }
    let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
    // SAFETY : `wide` se termine par un zéro et vit pendant l'appel ; `item` est locale et reçoit l'identifiant.
    unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut item, 0, None) }
        .map_err(|_| LocationError::Failed)?;
    if item.is_null() { Err(LocationError::Failed) } else { Ok(ItemId(item)) }
}

/// Ouvre l'Explorateur sur le dossier du fichier avec le fichier sélectionné. Le fichier doit exister : un fichier
/// supprimé entre-temps est une erreur lisible (`Missing`), pas une fenêtre sur un autre dossier.
pub fn reveal(path: &Path) -> Result<(), LocationError> {
    if !path.is_file() {
        return Err(LocationError::Missing);
    }
    // SAFETY : COM est initialisé pour ce fil (ou l'était déjà : S_FALSE ; ou l'est autrement : RPC_E_CHANGED_MODE, sans
    // suite ici). L'identifiant est valide pendant l'appel et libéré ensuite.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let item = item_id(path)?;
        SHOpenFolderAndSelectItems(item.0, None, 0).map_err(|_| LocationError::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("utsushi-emplacement-test-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dossier de test");
        dir
    }

    #[test]
    fn given_a_missing_file_when_revealed_then_the_error_says_it_is_missing_and_nothing_opens() {
        // C83 : fichier supprimé, erreur lisible, aucune fenêtre.
        let dir = scratch("absent");
        assert_eq!(reveal(&dir.join("ZZ-TEST-absent.mp4")), Err(LocationError::Missing));
        assert_eq!(reveal(&dir), Err(LocationError::Missing), "un dossier n'est pas un fichier");
        assert_eq!(LocationError::Missing.kind(), ErrorKind::Missing);
        assert_eq!(LocationError::Failed.kind(), ErrorKind::LocationFailed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_names_with_spaces_ampersands_commas_and_percent_when_parsed_then_the_shell_reads_them_as_they_are() {
        // C83 : le nom n'est jamais relu par un analyseur de ligne de commande. Le guillemet est interdit dans un nom
        // de fichier Windows ; il est essayé en chemin inexistant (refus propre, pas d'injection).
        let dir = scratch("noms");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        for name in ["ZZ-TEST a & b.mp4", "ZZ-TEST,x ; y.mp4", "ZZ-TEST %PATH% $x.mp4", "ZZ-TEST é à ü.mp4"] {
            let file = dir.join(name);
            fs::write(&file, b"").expect("fichier de test");
            assert!(item_id(&file).is_ok(), "{name}");
        }
        assert!(item_id(&dir.join("ZZ-TEST \"x\" & calc.mp4")).is_err(), "nom avec guillemets : refusé, pas exécuté");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Vérification à la main (elle affiche une fenêtre de l'Explorateur) : `cargo test -p utsushi-app --lib
    /// -- --ignored explorer_shows`, puis relire la sélection (voir `docs/INTERFACE.md`).
    #[test]
    #[ignore = "ouvre une vraie fenêtre de l'Explorateur sur l'écran de l'utilisateur"]
    fn explorer_shows_the_file_selected_even_with_spaces_and_ampersands_in_its_name() {
        let dir = std::env::temp_dir().join("utsushi-emplacement-manuel");
        fs::create_dir_all(&dir).expect("dossier de test");
        for name in ["ZZ-TEST autre.mp4", "ZZ-TEST a & b, c.mp4"] {
            fs::write(dir.join(name), b"").expect("fichier de test");
        }
        reveal(&dir.join("ZZ-TEST a & b, c.mp4")).expect("l'Explorateur s'ouvre");
        std::thread::sleep(std::time::Duration::from_secs(4));
    }

    #[test]
    fn given_a_path_with_an_embedded_zero_when_parsed_then_it_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        let wide: Vec<u16> = "C:\\ZZ-TEST\0.mp4".encode_utf16().collect();
        let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&wide));
        assert!(item_id(&path).is_err());
    }
}
