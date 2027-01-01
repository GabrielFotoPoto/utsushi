//! Causes d'arrêt d'un fils, avec un texte lisible pour l'utilisateur. Aucune cause ne porte de chemin
//! ni de nom de fichier : le texte est choisi ici, pas par le fils.

use std::fmt;

use utsushi_ipc::{ErrorCode, IpcError};

/// Pourquoi le principal a cessé de faire confiance à un fils (ou pourquoi le fils s'est arrêté).
/// Après une défaillance le fils est tué et ne se réutilise pas : le principal en lance un autre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Trame illisible (longueur, type, version, troncature) ou message valide hors contrat (C15).
    Ipc(IpcError),
    /// Le fils a annoncé lui-même un échec.
    Reported(ErrorCode),
    /// Le fils s'est arrêté seul ; le code de sortie est conservé.
    Exited(u32),
    /// Le fils a fermé le tube (ou quitté) avant de répondre au `Hello` du principal :
    /// comportement typique d'un fils d'une version antérieure du protocole qui rejette le `Hello`.
    IncompatibleHandshake(Option<u32>),
    /// Le tube s'est fermé alors que le fils tournait encore : il a été tué.
    Lost,
    /// Pas de poignée de main dans le délai.
    HandshakeTimeout,
    /// Pas de sonde dans le délai (analyse).
    ProbeTimeout,
    /// Aucune image dans le délai alors que le principal en attendait une (C13).
    NoFrame,
    /// Une fence annoncée n'a pas été signalée dans le délai (C13).
    FenceTimeout,
    /// Aucune réponse à une fenêtre d'images de sous-titres dans le délai (v8, ST.0).
    SubtitleWindowTimeout,
    /// La mesure de volume EBU R128 n'a pas répondu dans le délai imparti (30 s, #7).
    AudioMeasureTimeout,
    /// Le fils ne lit plus ses commandes : la file d'envoi est pleine.
    Overloaded,
}

impl Failure {
    /// Le fils parle une autre version du protocole (ou un autre protocole) : un composant d'une autre
    /// livraison, pas une faute du fichier. Aucune négociation (D11) : le fils est arrêté et l'erreur est typée.
    pub fn is_incompatible(&self) -> bool {
        matches!(
            self,
            Failure::Ipc(IpcError::UnsupportedVersion(_) | IpcError::BadMagic) | Failure::IncompatibleHandshake(_)
        )
    }

    /// Texte à afficher à l'utilisateur. Le détail technique reste dans `Debug` et le journal.
    pub fn user_message(&self) -> &'static str {
        match self {
            Failure::Ipc(IpcError::UnsupportedVersion(_) | IpcError::BadMagic) | Failure::IncompatibleHandshake(_) => {
                "Un composant de lecture est incompatible avec cette version d'Utsushi."
            }
            Failure::Ipc(_) => "Le processus de lecture a envoyé des données invalides et a été arrêté.",
            Failure::Reported(code) => reported_message(*code),
            Failure::Exited(_) | Failure::Lost => "Le processus de lecture s'est arrêté de façon inattendue.",
            Failure::HandshakeTimeout | Failure::ProbeTimeout => "Le processus de lecture ne répond pas.",
            Failure::NoFrame => "La lecture est bloquée : aucune image reçue depuis trop longtemps.",
            Failure::FenceTimeout => "La carte graphique ne termine pas une image : lecture arrêtée.",
            Failure::SubtitleWindowTimeout => "Les sous-titres en image ne répondent plus : ils sont arrêtés.",
            Failure::AudioMeasureTimeout => "L'analyse du volume n'a pas abouti dans le délai imparti.",
            Failure::Overloaded => "Le processus de lecture ne répond plus aux commandes.",
        }
    }
}

fn reported_message(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::OpenFailed => "Le fichier n'a pas pu être ouvert.",
        ErrorCode::UnsupportedFormat => "Ce format de fichier n'est pas pris en charge.",
        ErrorCode::CorruptMedia => "Le fichier est endommagé et ne peut pas être lu.",
        ErrorCode::GpuMismatch => "La carte graphique du décodage ne correspond pas à celle de l'affichage.",
        ErrorCode::GpuSharingUnsupported => "Cette carte graphique ne permet pas le partage d'images.",
        ErrorCode::LimitExceeded => "Le fichier dépasse les limites prises en charge.",
        ErrorCode::Internal => "Le processus de lecture a rencontré une erreur interne.",
        ErrorCode::NotSupported => "Le processus de lecture ne prend pas encore en charge cette commande.",
        ErrorCode::SystemExtensionMissing => "Une extension système requise pour ce format n'est pas installée.",
        ErrorCode::UnsupportedProfile => "Ce profil vidéo n'est pas pris en charge par la carte graphique.",
        ErrorCode::DecoderFailed => "Le décodeur système n'a pas pu traiter ce flux.",
        ErrorCode::UnsupportedAudioAc3 => {
            "Un flux audio AC-3 ou E-AC-3 brut, hors conteneur, n'est pas pris en charge par cette version."
        }
        ErrorCode::UnsupportedAudio => "Ce format audio n'est pas pris en charge par cette version.",
        ErrorCode::UnsupportedBitDepth => {
            "Les vidéos de plus de 8 bits ne sont pas prises en charge par cette version."
        }
        ErrorCode::UnsupportedChroma => {
            "Cette chrominance vidéo (hors 4:2:0) n'est pas prise en charge par cette version."
        }
        ErrorCode::UnsupportedSubtitle => "Ce format de sous-titres n'est pas pris en charge par cette version.",
        ErrorCode::SubtitleTooLarge
        | ErrorCode::SubtitleEventLimit
        | ErrorCode::SubtitleTagLimit
        | ErrorCode::SubtitleElementLimit => "Ces sous-titres dépassent les limites prises en charge.",
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.user_message())
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_failure_has_a_message_without_path_separator() {
        let mut all = vec![
            Failure::Ipc(IpcError::Truncated),
            Failure::Ipc(IpcError::UnsupportedVersion(1)),
            Failure::Ipc(IpcError::BadMagic),
            Failure::Exited(3),
            Failure::IncompatibleHandshake(Some(3)),
            Failure::Lost,
            Failure::HandshakeTimeout,
            Failure::ProbeTimeout,
            Failure::NoFrame,
            Failure::FenceTimeout,
            Failure::AudioMeasureTimeout,
            Failure::Overloaded,
        ];
        all.extend(ErrorCode::ALL.iter().map(|code| Failure::Reported(*code)));
        for failure in all {
            let text = failure.to_string();
            assert!(!text.is_empty());
            assert!(!text.contains(['\\', '/']), "{failure:?}");
        }
    }

    #[test]
    fn given_a_raw_ac3_stream_when_refused_then_the_message_speaks_of_a_stream_outside_any_container() {
        let text = Failure::Reported(ErrorCode::UnsupportedAudioAc3).to_string();
        assert!(text.contains("AC-3 ou E-AC-3 brut, hors conteneur"), "{text}");
        assert!(!text.contains("décode pas"), "l'AC-3 et l'E-AC-3 sont décodés en conteneur : {text}");
    }
}
