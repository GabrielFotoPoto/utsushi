//! Tests à l'aléatoire (premier harnais de fuzzing du sous-lot 1.5) : générateur maison à graine fixe,
//! donc rejouable. `UTSUSHI_FUZZ_ITERATIONS` allonge la série à la demande (par défaut : série courte).

mod commun;

use commun::{VirtualFile, assert_contract};
use utsushi_analyze::corpus::{INTERESTING_U32, Rng, mutate, reference_file, samples};
use utsushi_analyze::probe;

fn iterations(default: usize) -> usize {
    std::env::var("UTSUSHI_FUZZ_ITERATIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn essaie(bytes: &[u8]) {
    let mut fichier = VirtualFile::from_bytes(bytes);
    match probe(&mut fichier) {
        Ok(info) => assert_contract(&info),
        Err(erreur) => {
            let _ = (erreur.code(), erreur.to_string());
        }
    }
    fichier.assert_within_budget();
}

#[test]
fn given_des_mutations_du_film_de_reference_when_on_les_sonde_then_jamais_de_panic_et_toujours_dans_les_bornes() {
    let base = reference_file();
    let mut rng = Rng::new(0x5EED_0015);
    for _ in 0..iterations(20_000) {
        essaie(&mutate(&mut rng, &base));
    }
}

#[test]
fn given_des_mutations_de_chaque_echantillon_du_corpus_when_on_les_sonde_then_jamais_de_panic() {
    let mut rng = Rng::new(0x5EED_0016);
    let corpus = samples();
    for _ in 0..iterations(10_000) {
        let base = &corpus[rng.below(corpus.len())].bytes;
        essaie(&mutate(&mut rng, base));
    }
}

#[test]
fn given_des_octets_purement_aleatoires_when_on_les_sonde_then_erreur_typee() {
    let mut rng = Rng::new(0x5EED_0017);
    for _ in 0..iterations(5_000) {
        let len = rng.below(400);
        let bytes: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
        essaie(&bytes);
    }
}

#[test]
fn given_des_champs_de_taille_pieges_a_chaque_position_when_on_sonde_then_jamais_de_panic() {
    // Exhaustif : chaque position de mot de 32 bits du film de référence, chaque valeur piège.
    let base = reference_file();
    for at in 0..base.len() {
        for value in INTERESTING_U32 {
            let mut bytes = base.clone();
            for (i, b) in value.to_be_bytes().iter().enumerate() {
                if let Some(slot) = bytes.get_mut(at + i) {
                    *slot = *b;
                }
            }
            essaie(&bytes);
        }
    }
}

#[test]
fn given_chaque_octet_du_film_de_reference_when_on_le_remplace_par_les_256_valeurs_then_jamais_de_panic() {
    let base = reference_file();
    for at in 0..base.len() {
        for value in 0..=255u8 {
            let mut bytes = base.clone();
            bytes[at] = value;
            essaie(&bytes);
        }
    }
}

#[test]
fn given_les_mutations_de_la_graine_fixe_when_on_compte_les_issues_then_les_deux_issues_sont_exercees() {
    // Garde-fou contre un test à l'aléatoire vide : des mutations acceptées et des mutations refusées.
    let base = reference_file();
    let mut rng = Rng::new(0x5EED_0015);
    let (mut acceptees, mut refusees) = (0, 0);
    for _ in 0..2_000 {
        match probe(VirtualFile::from_bytes(&mutate(&mut rng, &base))) {
            Ok(_) => acceptees += 1,
            Err(_) => refusees += 1,
        }
    }
    assert!(acceptees >= 100 && refusees >= 100, "{acceptees} acceptées, {refusees} refusées");
}
