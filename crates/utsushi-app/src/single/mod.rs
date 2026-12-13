//! Instance unique (sous-lot 2.2, #64) : un second lancement transmet sa commande à l'instance ouverte, puis se ferme.
//!
//! **Frontière de confiance nouvelle** : un autre processus parle au principal par un tube nommé local (jamais un
//! socket, C18). Ce qui voyage est la `Command` de C42 et rien d'autre (D13) : ouvrir un fichier, plein écran. Aucun
//! pilotage du lecteur (lecture, volume, fermeture) ne passe par ce canal.
//!
//! - [`wire`] : le message, strict et borné ;
//! - [`server`] : le tube, réservé au compte courant (DACL et niveau d'intégrité), lu avec des délais ;
//! - [`client`] : le second lancement, qui vérifie le créateur du tube avant d'envoyer, puis attend la décision du serveur ;
//! - ce module : choisir entre rejoindre, devenir l'instance, ou démarrer seul.
#![allow(unsafe_code)]

pub mod client;
pub mod handoff;
mod identity;
mod io;
pub mod server;
pub mod wire;

use std::io as std_io;

pub use client::Outcome;
pub use identity::Sid;
pub use io::PipeName;
pub use server::{Commit, CreateError, Listener, Server};
use utsushi_ui::cmdline::Command;

/// Message du second lancement qui n'a reçu aucune décision de l'instance (code de sortie 3). Il ne dit pas que le
/// fichier n'a pas été ouvert : ce lancement l'ignore, l'instance a pu l'ouvrir.
pub const NO_ANSWER_MESSAGE: &str = "Utsushi : une instance d'Utsushi est ouverte mais ne répond pas. Le fichier n'a peut-être pas été ouvert : réessayez dans un instant.";

/// Ce que ce lancement doit faire une fois le canal consulté.
pub enum Acquired {
    /// L'instance ouverte a pris la commande : sortir avec le code 0 (C50).
    Joined,
    /// Aucune instance : celle-ci le devient, le tube est réservé ; à servir quand la fenêtre est prête.
    Primary(Listener),
    /// La commande a pu être reçue mais l'instance n'a rien décidé (garde de sécurité écoulée, ou tube rompu avant la
    /// décision) : ne rien ouvrir, afficher un message et sortir avec un code non nul.
    NoAnswer,
    /// Démarrer seul, sans canal ; le cas échéant, l'événement fixe à journaliser (jamais de chemin).
    Alone(Option<Notice>),
}

/// Événements fixes du journal (`DONNEES-LOCALES.md`) : aucun ne porte de chemin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// Une instance existe mais n'a pas répondu à temps (C54).
    NotJoined,
    /// Le tube est déjà tenu par un autre processus, ou refusé : pas de canal (C55).
    PipeRefused,
}

/// Le nom du tube et le compte à qui il est réservé.
pub struct Channel {
    name: PipeName,
    owner: Sid,
    session: u32,
}

impl Channel {
    /// Le canal du compte et de la session courants : un tube par compte et par session.
    pub fn for_current_user() -> std_io::Result<Channel> {
        let owner = Sid::current()?;
        let name = format!(r"\\.\pipe\Utsushi.instance.v1.{}.{}", owner.to_text()?, identity::current_session()?);
        #[cfg(debug_assertions)]
        let name = match test_tag() {
            Some(tag) => format!("{name}.test.{tag}"),
            None => name,
        };
        Channel::with_name(&name, owner)
    }

    /// Un canal de nom donné (tests : un nom unique par test, pour ne jamais toucher à l'instance de l'utilisateur).
    /// Un nom vide ou contenant un zéro est refusé.
    pub fn with_name(name: &str, owner: Sid) -> std_io::Result<Channel> {
        Ok(Channel { name: PipeName::new(name)?, owner, session: identity::current_session()? })
    }

    pub fn create_listener(&self) -> Result<Listener, CreateError> {
        Listener::create(&self.name, &self.owner)
    }

    pub fn forward(&self, command: &Command) -> Outcome {
        self.forward_within(command, client::Deadlines::default())
    }

    /// Comme [`Channel::forward`], avec des bornes données (tests : une garde de sécurité courte).
    pub fn forward_within(&self, command: &Command, deadlines: client::Deadlines) -> Outcome {
        client::forward(&self.name, &self.owner, self.session, command, deadlines)
    }

    /// Décide du sort de ce lancement. `--new-window` n'utilise pas le canal et ne le prend pas (C51).
    pub fn acquire(&self, command: &Command) -> Acquired {
        if command.new_window {
            return Acquired::Alone(None);
        }
        // Deux lancements simultanés : l'un crée le tube, l'autre échoue à le créer et rejoint le premier.
        for _ in 0..3 {
            match self.forward(command) {
                Outcome::Forwarded => return Acquired::Joined,
                Outcome::Unreachable => return Acquired::Alone(Some(Notice::NotJoined)),
                Outcome::Untrusted => return Acquired::Alone(Some(Notice::PipeRefused)),
                Outcome::NotSent => return Acquired::Alone(None),
                Outcome::NoAnswer => return Acquired::NoAnswer,
                Outcome::NoInstance => match self.create_listener() {
                    Ok(listener) => return Acquired::Primary(listener),
                    Err(CreateError::Taken) => {}
                    Err(CreateError::Os(_)) => return Acquired::Alone(Some(Notice::PipeRefused)),
                },
            }
        }
        Acquired::Alone(Some(Notice::PipeRefused))
    }
}

/// Étiquette de test lue de l'environnement : **absente des versions livrées** (`debug_assertions`), alphanumérique et
/// courte, pour que les tests de bout en bout n'entrent jamais en collision avec le lecteur de l'utilisateur.
#[cfg(debug_assertions)]
fn test_tag() -> Option<String> {
    let tag = std::env::var("UTSUSHI_TEST_PIPE_TAG").ok()?;
    (!tag.is_empty() && tag.len() <= 32 && tag.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(tag)
}

#[cfg(test)]
mod tests {
    use super::NO_ANSWER_MESSAGE;

    #[test]
    fn given_no_answer_from_the_instance_when_the_message_is_shown_then_it_does_not_claim_the_file_was_not_opened() {
        assert!(NO_ANSWER_MESSAGE.contains("peut-être"), "{NO_ANSWER_MESSAGE}");
        assert!(NO_ANSWER_MESSAGE.contains("réessayez"), "{NO_ANSWER_MESSAGE}");
        assert!(!NO_ANSWER_MESSAGE.contains("n'a pas été ouvert"), "{NO_ANSWER_MESSAGE}");
    }
}
