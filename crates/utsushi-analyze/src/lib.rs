//! Processus d'analyse sans droits : sonde bornée du conteneur MP4 (sous-lot 1.5 du lot 1).
//!
//! La sonde ne lit que les boîtes nécessaires (`ftyp`, `moov`, `mvhd`, `trak`, `hdlr`, `stsd`) pour
//! produire les champs du contrat [`ProbeInfo`] : durée, dimensions, codec, nombre de pistes. Ce n'est
//! **pas** un démultiplexeur : au lot 1 le démultiplexage est fait par Media Foundation dans le processus
//! de décodage (D3 de `docs/LOT-1.md`) ; la sonde éprouve la frontière du processus d'analyse.
//!
//! Garanties, vérifiées par le corpus et les tests à l'aléatoire :
//! - aucune allocation guidée par le fichier (tampons de taille constante sur la pile) ;
//! - lectures bornées : [`limits::MAX_BYTES_READ`] octets au plus, [`limits::MAX_BOXES`] boîtes au plus ;
//! - aucune récursion : la profondeur de lecture est celle du chemin `moov/trak/mdia/minf/stbl/stsd`
//!   (6 niveaux), les autres boîtes sont sautées d'après leur taille, jamais ouvertes ;
//! - toute erreur est typée ([`ProbeError`]), sans chemin ni texte venu du fichier ; aucun panic.
//!
//! Le branchement au tube du processus d'analyse (`Open` avec poignée, réponse `Probe` ou `Error`)
//! dépend du sous-lot 1.3 ; [`reply`] fait la correspondance avec les messages du contrat.

#![forbid(unsafe_code)]

#[cfg(feature = "corpus")]
pub mod corpus;
mod error;
pub mod limits;
mod probe;

pub use error::ProbeError;
pub use probe::{probe, reply};
