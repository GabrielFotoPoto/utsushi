//! Corpus de regression ST.20 : graines et fichiers mutes synthetiques ZZ-TEST-*.
//!
//! Les fiches des analyseurs attendent 6 graines et au moins 50 fichiers mutes
//! par format. Le rejeu actif ne concerne que SRT (analyseur #218 deja fusionne) ;
//! les autres formats restent ignores avec le lot attendu et seront actives a
//! leur fusion, sans modifier les donnees du corpus.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use utsushi_analyze::subtitles::srt::parse_srt;

const MAX_TIME: Duration = Duration::from_secs(2);
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MIN_MUTANTS: usize = 50;
const FORMATS: [&str; 6] = ["srt", "webvtt", "ass", "tx3g", "pgs", "vobsub"];
const SEED_STEMS: [&str; 6] = ["01-valid", "02-bom-utf8", "03-utf16le", "04-cp1252", "05-hostile", "06-utf16-invalide"];
const FORBIDDEN_PATHS: [&str; 7] = ["c:\\users", "c:/users", "\\users\\", "/users/", "/home/", "e:\\", "e:/"];

fn corpus_dir(format: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds").join(format)
}

fn corpus_files(format: &str) -> Vec<PathBuf> {
    let dir = corpus_dir(format);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|erreur| panic!("corpus ST.20 introuvable ({}): {erreur}", dir.display()))
        .map(|entree| entree.expect("entree lisible").path())
        .filter(|chemin| chemin.is_file())
        .collect();
    files.sort();
    files
}

fn est_graine(nom: &str) -> bool {
    SEED_STEMS.iter().any(|debut| nom.starts_with(debut))
}

fn est_mutant(nom: &str) -> bool {
    nom.starts_with("mut-")
}

fn nom_fichier(chemin: &Path) -> String {
    chemin.file_name().expect("nom de fichier").to_string_lossy().into_owned()
}

fn contient_marqueur(nom: &str, octets: &[u8]) -> bool {
    if nom.contains("ZZ-TEST") || octets.windows(7).any(|fenetre| fenetre == b"ZZ-TEST") {
        return true;
    }
    for (bom, encodage) in [(&[0xFF, 0xFE][..], "utf-16-le"), (&[0xFE, 0xFF][..], "utf-16-be")] {
        if let Some(pos) = octets.windows(2).position(|fenetre| fenetre == bom) {
            let reste = &octets[pos + 2..];
            if encodage == "utf-16-le" {
                let unites: Vec<u16> =
                    reste.as_chunks::<2>().0.iter().map(|paire| u16::from_le_bytes(*paire)).collect();
                if String::from_utf16_lossy(&unites).contains("ZZ-TEST") {
                    return true;
                }
            } else {
                let unites: Vec<u16> =
                    reste.as_chunks::<2>().0.iter().map(|paire| u16::from_be_bytes(*paire)).collect();
                if String::from_utf16_lossy(&unites).contains("ZZ-TEST") {
                    return true;
                }
            }
        }
    }
    String::from_utf8_lossy(octets).contains("ZZ-TEST")
}

fn contient_courriel(bas: &[u8]) -> bool {
    for (i, &octet) in bas.iter().enumerate() {
        if octet != b'@' {
            continue;
        }
        let local = bas[..i]
            .iter()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-'))
            .count();
        let debut_domaine = i + 1;
        let domaine_len =
            bas[debut_domaine..].iter().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')).count();
        let domaine = &bas[debut_domaine..debut_domaine + domaine_len];
        if local == 0 {
            continue;
        }
        if let Some(point) = domaine.iter().rposition(|&c| c == b'.') {
            let tld = &domaine[point + 1..];
            if tld.len() >= 2 && tld.iter().all(u8::is_ascii_alphabetic) {
                return true;
            }
        }
    }
    false
}

fn contient_adresse_ip(bas: &[u8]) -> bool {
    let mut i = 0;
    while i < bas.len() {
        if !bas[i].is_ascii_digit() || (i > 0 && (bas[i - 1].is_ascii_digit() || bas[i - 1] == b'.')) {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut groupes = 0;
        let mut trouve = false;
        loop {
            let debut = j;
            while j < bas.len() && bas[j].is_ascii_digit() && j - debut < 3 {
                j += 1;
            }
            let len = j - debut;
            if len == 0 || (j < bas.len() && bas[j].is_ascii_digit()) {
                break;
            }
            let mut valeur = 0u16;
            for &chiffre in &bas[debut..j] {
                valeur = valeur * 10 + u16::from(chiffre - b'0');
            }
            if valeur > 255 {
                break;
            }
            groupes += 1;
            if groupes == 4 {
                if j == bas.len() || (!bas[j].is_ascii_digit() && bas[j] != b'.') {
                    trouve = true;
                }
                break;
            }
            if j < bas.len() && bas[j] == b'.' {
                j += 1;
                continue;
            }
            break;
        }
        if trouve {
            return true;
        }
        i = j.max(i + 1);
    }
    false
}

fn contient_donnee_interdite(octets: &[u8]) -> bool {
    let bas = octets.to_ascii_lowercase();
    FORBIDDEN_PATHS.iter().any(|motif| bas.windows(motif.len()).any(|f| f == motif.as_bytes()))
        || contient_courriel(&bas)
        || contient_adresse_ip(&bas)
}

fn verifier_corpus(format: &str) {
    let fichiers = corpus_files(format);
    assert!(!fichiers.is_empty(), "{format}: corpus vide");
    let mut noms = std::collections::HashSet::new();
    let mut graines = Vec::new();
    let mut mutants = 0usize;
    for chemin in &fichiers {
        let nom = nom_fichier(chemin);
        assert!(noms.insert(nom.clone()), "{format}: nom en double {nom}");
        let donnees = fs::read(chemin).unwrap_or_else(|erreur| panic!("{format}: lecture de {nom}: {erreur}"));
        assert!(
            (donnees.len() as u64) < MAX_FILE_BYTES,
            "{format}: fichier trop gros ({nom}, {} octets)",
            donnees.len()
        );
        assert!(contient_marqueur(&nom, &donnees), "{format}: marqueur ZZ-TEST absent de {nom}");
        assert!(
            !contient_donnee_interdite(nom.as_bytes()) && !contient_donnee_interdite(&donnees),
            "{format}: donnee personnelle interdite (chemin, courriel ou IP) dans {nom}"
        );
        if est_graine(&nom) {
            graines.push(nom.clone());
        }
        if est_mutant(&nom) {
            mutants += 1;
        }
    }
    assert!(mutants >= MIN_MUTANTS, "{format}: {mutants} fichiers mutes, au moins {MIN_MUTANTS} attendus");
    for debut in SEED_STEMS {
        let associees: Vec<&String> = graines.iter().filter(|nom| nom.starts_with(debut)).collect();
        assert!(!associees.is_empty(), "{format}: graine {debut} absente");
        if format == "vobsub" {
            assert!(
                associees.iter().any(|nom| nom.contains(".idx.")),
                "{format}: index .idx absent pour la graine {debut}"
            );
            assert!(
                associees.iter().any(|nom| nom.contains(".sub.")),
                "{format}: paquet .sub absent pour la graine {debut}"
            );
        }
    }
    assert!(graines.len() >= SEED_STEMS.len(), "{format}: graines insuffisantes");
}

fn rejouer_fichiers(format: &str, analyser: impl Fn(&[u8]) -> Result<(), String>) {
    let fichiers = corpus_files(format);
    let mut acceptes = 0usize;
    let mut refuses = 0usize;
    for chemin in &fichiers {
        let nom = nom_fichier(chemin);
        let donnees = fs::read(chemin).unwrap_or_else(|erreur| panic!("{format}: lecture de {nom}: {erreur}"));
        assert!((donnees.len() as u64) < MAX_FILE_BYTES, "{format}: fichier trop gros ({nom})");
        let debut = Instant::now();
        let resultat = catch_unwind(AssertUnwindSafe(|| analyser(&donnees)));
        let duree = debut.elapsed();
        assert!(duree < MAX_TIME, "{format}: analyse trop lente sur {nom} ({duree:?}, borne {MAX_TIME:?})");
        match resultat {
            Err(_) => panic!("{format}: l'analyseur a panique sur {nom}"),
            Ok(Ok(())) => acceptes += 1,
            Ok(Err(raison)) => {
                assert!(!raison.contains("ZZ-TEST"), "{format}: l'erreur de {nom} cite le fichier");
                refuses += 1;
            }
        }
    }
    assert!(acceptes > 0, "{format}: aucun fichier accepte");
    assert!(refuses > 0, "{format}: aucun fichier refuse");
}

#[test]
fn given_le_corpus_sous_titres_when_on_le_controle_then_chaque_format_a_six_graines_et_cinquante_mutants() {
    for format in FORMATS {
        verifier_corpus(format);
    }
}

#[test]
fn given_le_corpus_sous_titres_when_on_cherche_des_donnees_personnelles_then_aucune() {
    for format in FORMATS {
        for chemin in corpus_files(format) {
            let nom = nom_fichier(&chemin);
            let donnees = fs::read(&chemin).expect("lecture du corpus");
            assert!(contient_marqueur(&nom, &donnees), "{format}: marqueur ZZ-TEST absent de {nom}");
            assert!(
                !contient_donnee_interdite(&donnees),
                "{format}: donnee personnelle interdite (chemin, courriel ou IP) dans {nom}"
            );
        }
    }
}

#[test]
fn given_le_corpus_srt_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    rejouer_fichiers("srt", |octets| parse_srt(octets).map(|_| ()).map_err(|erreur| erreur.to_string()));
}

#[test]
#[ignore = "attend le lot ST.2 (analyseur WebVTT) : activer en appelant parse_webvtt"]
fn given_le_corpus_webvtt_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    // Activer au lot ST.2 : rejouer fuzz/seeds/webvtt avec l'analyseur WebVTT.
    verifier_corpus("webvtt");
}

#[test]
#[ignore = "attend le lot ST.3 (analyseur ASS/SSA) : activer en appelant parse_ass"]
fn given_le_corpus_ass_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    // Activer au lot ST.3 : rejouer fuzz/seeds/ass avec l'analyseur ASS/SSA.
    verifier_corpus("ass");
}

#[test]
#[ignore = "attend le lot ST.4 (analyseur tx3g) : activer en appelant parse_tx3g"]
fn given_le_corpus_tx3g_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    // Activer au lot ST.4 : rejouer fuzz/seeds/tx3g avec l'analyseur tx3g.
    verifier_corpus("tx3g");
}

#[test]
#[ignore = "attend le lot ST.5 (decodeur PGS) : activer en appelant le decodeur PGS"]
fn given_le_corpus_pgs_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    // Activer au lot ST.5 : rejouer fuzz/seeds/pgs avec le decodeur PGS.
    verifier_corpus("pgs");
}

#[test]
#[ignore = "attend le lot ST.6 (decodeur VobSub) : activer avec le couple .idx/.sub"]
fn given_le_corpus_vobsub_when_rejoue_sur_l_analyseur_then_resultat_ou_erreur_typee_sans_panique() {
    // Activer au lot ST.6 : rejouer fuzz/seeds/vobsub avec le decodeur VobSub.
    verifier_corpus("vobsub");
}
