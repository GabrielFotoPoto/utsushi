//! Fuzzing court de la CI (cadrage du lot 1, recette 1.10) : des entrées mutées à graine, un budget de temps par
//! cible, et pour chaque défaut l'entrée fautive écrite dans un fichier que la CI publie en artefact.
//!
//! Ce n'est pas un fuzzer guidé par la couverture (libFuzzer) : les mutations sont celles du corpus de la sonde
//! (`utsushi_analyze::corpus::mutate`), la graine change à chaque passage de la CI et s'affiche, donc un défaut se
//! rejoue avec `--seed`. Aucune dépendance externe. Données fabriquées seulement.

#![cfg(windows)]
#![deny(unsafe_code)]

pub mod harness;
pub mod targets;
