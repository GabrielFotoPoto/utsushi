//! Corpus de fichiers corrompus (C10) : chaque échantillon est rejoué et son résultat comparé.

mod commun;

use std::collections::HashSet;

use commun::{VirtualFile, assert_contract};
use utsushi_analyze::corpus::{Core, Expected, samples};
use utsushi_analyze::probe;

#[test]
fn given_le_corpus_genere_when_on_le_compte_then_au_moins_50_fichiers_corrompus_aux_noms_uniques() {
    let corpus = samples();
    let corrompus = corpus.iter().filter(|s| matches!(s.expected, Expected::Error(_) | Expected::AnyError)).count();
    assert!(corrompus >= 50, "{corrompus} fichiers corrompus");
    let noms: HashSet<_> = corpus.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(noms.len(), corpus.len(), "noms en double");
}

#[test]
fn given_le_corpus_when_on_le_genere_deux_fois_then_les_octets_sont_identiques() {
    let (a, b) = (samples(), samples());
    assert_eq!(a.len(), b.len());
    assert!(a.iter().zip(&b).all(|(x, y)| x.name == y.name && x.bytes == y.bytes));
}

#[test]
fn given_chaque_echantillon_when_on_le_sonde_then_le_resultat_attendu_sans_panic_et_dans_les_bornes() {
    for sample in samples() {
        let mut fichier = VirtualFile::from_bytes(&sample.bytes);
        let result = probe(&mut fichier);
        fichier.assert_within_budget();
        match (&sample.expected, &result) {
            (Expected::Probe(attendu), Ok(info)) => assert_eq!(attendu, info, "{}", sample.name),
            (Expected::Core(attendu), Ok(info)) => assert_eq!(attendu, &Core::of(info), "{}", sample.name),
            (Expected::Error(attendue), Err(erreur)) => assert_eq!(attendue, erreur, "{}", sample.name),
            (Expected::AnyError | Expected::Unchecked, Err(_)) => {}
            (Expected::Unchecked, Ok(_)) => {}
            (attendu, obtenu) => panic!("{} : attendu {attendu:?}, obtenu {obtenu:?}", sample.name),
        }
        if let Ok(info) = &result {
            assert_contract(info);
        }
    }
}

#[test]
fn given_un_echantillon_corrompu_when_il_est_refuse_then_le_code_du_contrat_est_defini_et_le_message_lisible() {
    for sample in samples() {
        if let Err(erreur) = probe(VirtualFile::from_bytes(&sample.bytes)) {
            let _code = erreur.code();
            let texte = erreur.to_string();
            assert!(!texte.is_empty() && !texte.contains(['\\', '/']), "{}", sample.name);
        }
    }
}
