//! Boucle du processus d'analyse : poignée de main, réception de la poignée de fichier par `Open`, sonde,
//! réponse `Probe` ou `Error`. Elle ne connaît ni les tubes ni les poignées du système : l'entrée, la sortie
//! et l'ouverture du fichier sont des paramètres, ce qui la rend testable sans processus. Le fils réel
//! (`utsushi-analyze-child`) y branche l'entrée et la sortie standard et `utsushi-process` pour la poignée.
//!
//! Le fichier n'est jamais atteint par un chemin : seule la valeur de poignée reçue dans `Open` est transmise
//! à `open`. Une seule analyse par processus : le fils répond puis rend la main (il s'arrête).

use std::io::{self, Read, Seek, Write};

use utsushi_ipc::{IpcError, Message, Role, read_message, write_message};

use crate::{ProbeError, probe, reply};

/// Pourquoi la boucle s'arrête sans avoir répondu à l'`Open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeError {
    /// Trame illisible, ou écriture impossible sur le tube.
    Ipc(IpcError),
    /// Message valide mais pas celui qu'on attend à ce stade (poignée de main d'un autre rôle, `Open` avant
    /// `Hello`...). Le principal est seul à parler au fils : c'est une faute du principal.
    Unexpected(utsushi_ipc::Kind),
    /// Le principal a fermé le tube avant d'avoir tout dit.
    Disconnected,
}

/// Sert une analyse : lit `Hello` du principal, répond `Hello`, lit `Open`, ouvre le fichier avec la valeur de
/// poignée reçue, sonde, répond `Probe` ou `Error` (un code, jamais de texte).
///
/// Une poignée que `open` refuse donne `Error(OpenFailed)`, comme tout échec de lecture ; seules les fautes de
/// protocole du principal sont renvoyées en `Err`.
pub fn serve<R: Read + Seek>(
    input: &mut impl Read,
    output: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
) -> Result<(), ServeError> {
    match receive(input) {
        Ok(Message::Hello { role: Role::Main }) => {}
        Ok(other) => return Err(ServeError::Unexpected(other.kind())),
        Err(error @ ServeError::Ipc(IpcError::UnsupportedVersion(_))) => {
            // Annonce notre propre Hello pour qu'un principal d'une version future diagnostique l'incompatibilité.
            let _ = send(output, &Message::Hello { role: Role::Analyze });
            return Err(error);
        }
        Err(error) => return Err(error),
    }
    send(output, &Message::Hello { role: Role::Analyze })?;

    let file_handle = match receive(input)? {
        Message::Open { file_handle, .. } => file_handle,
        other => return Err(ServeError::Unexpected(other.kind())),
    };
    let result = open(file_handle).map_err(|error| ProbeError::Io(error.kind())).and_then(probe);
    send(output, &reply(result))
}

fn receive(input: &mut impl Read) -> Result<Message, ServeError> {
    read_message(input).map_err(ServeError::Ipc)?.ok_or(ServeError::Disconnected)
}

fn send(output: &mut impl Write, message: &Message) -> Result<(), ServeError> {
    write_message(output, message).map(drop).map_err(ServeError::Ipc)
}
