//! Boucle du processus d'analyse de sous-titres (lot T.2b) : poignée de main, `Open` (le fichier SRT, par poignée en
//! lecture seule), lecture **bornée**, analyse (`subtitles::srt`), puis les cues en lots (`SubtitleCues`) ou une erreur
//! typée. Comme `serve`, elle ne connaît ni tube ni poignée du système : l'ouverture est un paramètre.
//!
//! Aucun chemin n'arrive ici, et aucun texte du fichier ne sort dans une erreur : un code (`ErrorCode`) seulement.

use std::io::{self, Read, Write};

use utsushi_ipc::{ErrorCode, Message};

use crate::serve::{ServeError, hello_and_open, send};
use crate::subtitles::srt::{MAX_SRT_BYTES, SrtError, parse_srt};
use crate::subtitles::transport::cue_messages;

/// Sert une analyse de sous-titres. Seules les fautes de protocole du principal sont renvoyées en `Err` ; un fichier
/// illisible, trop gros ou invalide reçoit une réponse `Error`.
pub fn serve_subtitles<R: Read>(
    input: &mut impl Read,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
) -> Result<(), ServeError> {
    let file_handle = hello_and_open(input, output)?;
    let reader = match open(file_handle) {
        Ok(reader) => reader,
        Err(_) => return send(output, &Message::Error { code: ErrorCode::OpenFailed }),
    };
    // Un octet de plus que la borne suffit à savoir que le fichier est trop gros : la lecture ne va jamais au-delà, même
    // sur une source sans fin.
    let mut bytes = Vec::new();
    if reader.take(MAX_SRT_BYTES as u64 + 1).read_to_end(&mut bytes).is_err() {
        return send(output, &Message::Error { code: ErrorCode::OpenFailed });
    }
    match parse_srt(&bytes) {
        Ok(cues) => {
            for message in cue_messages(&cues) {
                send(output, &message)?;
            }
            Ok(())
        }
        Err(error) => send(output, &Message::Error { code: code_of(&error) }),
    }
}

/// Dépassement d'une borne : `LimitExceeded` ; tout le reste (vide, minutage, structure) : `CorruptMedia`.
fn code_of(error: &SrtError) -> ErrorCode {
    match error {
        SrtError::TooLarge
        | SrtError::TooManyCues
        | SrtError::CueTooLarge
        | SrtError::TooManyTags
        | SrtError::TagNestingTooDeep => ErrorCode::LimitExceeded,
        _ => ErrorCode::CorruptMedia,
    }
}
