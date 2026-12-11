//! Le binaire `utsushi-analyze` : sonde ou erreur typée, sans chemin dans les messages, sans plantage
//! sur le corpus (critère du sous-lot 1.5).

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, Output};

use utsushi_analyze::corpus::{Expected, samples, write_to};

fn lance(args: &[&OsStr]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_utsushi-analyze")).args(args).output().expect("lancement du binaire")
}

/// Dossier temporaire propre à ce test, supprimé en fin de test (même en cas d'échec : `Drop`).
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("utsushi-analyze-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Temp(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn given_un_film_valide_when_on_lance_le_binaire_then_une_ligne_de_sonde_et_code_0() {
    let temp = Temp::new("valide");
    write_to(&temp.0).unwrap();
    let sortie = lance(&[temp.0.join("valide-reference.mp4").as_os_str()]);
    assert_eq!(sortie.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&sortie.stdout).trim(),
        "duree_ms=12000 largeur=1920 hauteur=1080 codec=h264 pistes=2"
    );
}

#[test]
fn given_le_corpus_when_on_lance_le_binaire_sur_les_fichiers_then_jamais_de_plantage_et_codes_coherents() {
    let temp = Temp::new("corpus");
    let noms = write_to(&temp.0).unwrap();
    assert!(noms.len() >= 50);
    // Tous les cas fabriqués avec une erreur précise, plus un fichier sur dix des autres (un processus par fichier).
    for (index, sample) in samples().iter().enumerate() {
        let precis = matches!(sample.expected, Expected::Error(_));
        if !precis && index % 10 != 0 {
            continue;
        }
        let chemin = temp.0.join(format!("{}.mp4", sample.name));
        let sortie = lance(&[chemin.as_os_str()]);
        let code = sortie.status.code();
        assert!(matches!(code, Some(0 | 1)), "{} : sortie {:?}", sample.name, sortie.status);
        if precis {
            assert_eq!(code, Some(1), "{}", sample.name);
            let erreur = String::from_utf8_lossy(&sortie.stderr);
            assert!(erreur.starts_with("erreur : "), "{erreur}");
            assert!(!erreur.contains(temp.0.to_string_lossy().as_ref()), "chemin dans le message : {erreur}");
            assert!(sortie.stdout.is_empty());
        }
    }
}

#[test]
fn given_un_fichier_inexistant_when_on_lance_le_binaire_then_code_1_sans_le_chemin() {
    let chemin = std::env::temp_dir().join("utsushi-analyze-inexistant-ZZ-TEST.mp4");
    let sortie = lance(&[chemin.as_os_str()]);
    assert_eq!(sortie.status.code(), Some(1));
    let erreur = String::from_utf8_lossy(&sortie.stderr);
    assert!(erreur.contains("n'a pas pu être ouvert") && !erreur.contains("ZZ-TEST"), "{erreur}");
}

#[test]
fn given_un_dossier_when_on_lance_le_binaire_then_code_1() {
    let sortie = lance(&[std::env::temp_dir().as_os_str()]);
    assert_eq!(sortie.status.code(), Some(1));
}

#[test]
fn given_un_usage_incorrect_when_on_lance_le_binaire_then_code_2() {
    assert_eq!(lance(&[]).status.code(), Some(2));
    assert_eq!(lance(&[OsStr::new("a"), OsStr::new("b")]).status.code(), Some(2));
}
