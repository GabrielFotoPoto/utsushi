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
//! - une boîte à occurrence unique (`mvhd`, `mdia`, `hdlr`, `minf`, `stbl`, `stsd`) répétée est refusée
//!   ([`ProbeError::DuplicateBox`]), dans les pistes lues (jusqu'à la première piste vidéo incluse) ;
//! - une durée toute à 1 (`mvhd`, ISO 14496-12) veut dire « inconnue » : la sonde renvoie 0 (le contrat n'a pas
//!   d'autre valeur), sans erreur ; un fichier fragmenté sans durée dans `mvhd` donne aussi 0 ;
//! - toute erreur est typée ([`ProbeError`]), sans chemin ni texte venu du fichier ; aucun panic.
//!
//! Le processus d'analyse réel (`utsushi-analyze-child`, Windows) branche [`serve`] sur son entrée et sa sortie
//! standard : poignée de main, `Open` avec la poignée du fichier, réponse `Probe` ou `Error` ; [`reply`] fait la
//! correspondance avec les messages du contrat. Le `unsafe` nécessaire pour prendre possession de la poignée
//! reçue reste dans `utsushi-process` : cette crate l'interdit.

#![forbid(unsafe_code)]

mod avi;
#[cfg(feature = "corpus")]
pub mod corpus;
#[cfg(feature = "corpus")]
pub mod corpus_avi;
#[cfg(feature = "corpus")]
pub mod corpus_mkv;
#[cfg(feature = "corpus")]
pub mod corpus_mov;
#[cfg(feature = "corpus")]
pub mod corpus_subtitles;
pub mod demux;
pub mod demux_mov;
pub mod demux_mov_text;
pub mod demux_stream;
mod error;
mod isobmff;
pub mod limits;
mod probe;
mod seek_buffered;
mod serve;
mod serve_subtitles;
pub mod subtitles;

pub use demux_mov::{DemuxError, DemuxPacket, DemuxTrackInfo, MovDemuxer};
pub use demux_stream::{DemuxStreamConfig, serve_demux_stdio, serve_demux_stream};
pub use error::ProbeError;
pub use probe::{probe, reply};
pub use serve::{ServeError, serve};
pub use serve_subtitles::{
    TrackSet, read_container_subtitle_track, read_container_subtitle_tracks, serve_subtitles, serve_subtitles_session,
    serve_subtitles_tracks,
};
pub use subtitles::srt::{Cue, CueLine, CueSpan, SrtError, parse_srt};
