//! Erreurs du rendu : chacune a un message lisible (sans chemin ni code brut) et dit si la faute
//! vient du fils de décodage (le principal doit alors l'arrêter) ou du poste (GPU, périphérique).

use std::fmt;
use std::time::Duration;

/// Objet partagé que le fils a annoncé par une poignée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedObject {
    Texture(usize),
    Fence,
}

impl fmt::Display for SharedObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SharedObject::Texture(slot) => write!(f, "la texture {slot}"),
            SharedObject::Fence => write!(f, "la fence"),
        }
    }
}

#[derive(Debug)]
pub enum RenderError {
    /// Aucun GPU matériel, ou un GPU qui n'accepte pas le partage de ressources par poignée NT
    /// (WARP, pilote d'affichage de base, certaines sessions de bureau à distance). Pas de repli (D2).
    GpuSharingUnsupported(String),
    /// Le décodeur travaille sur un autre adaptateur que le principal (C12) : refusé avant toute ouverture.
    AdapterMismatch { announced: u64, own: u64 },
    /// La poignée n'a pas pu être dupliquée ou ouverte comme ressource D3D12 partagée.
    HandleRejected { object: SharedObject, detail: String },
    /// La description réelle de la texture ouverte ne correspond pas à l'annonce (C16).
    TextureMismatch { slot: usize, field: &'static str, announced: String, actual: String },
    /// La fence n'a pas été signalée dans le délai (C13).
    FenceTimeout { fence_val: u64, waited: Duration },
    /// Un emplacement hors du pool importé (ou aucun pool importé).
    SlotOutOfPool { slot: u32, pool_len: usize },
    /// L'annonce viole les bornes du contrat (`utsushi-ipc`) : refusée avant toute ouverture.
    InvalidAnnouncement(String),
    /// Un pool est déjà importé : un seul `PoolInit` par session (`docs/IPC.md`).
    PoolAlreadyImported,
    /// Aucune image n'a encore été montrée, ou un seek a rendu les textures.
    NothingToShow,
    /// Le périphérique graphique est perdu ou détruit : le moteur recrée le rendu et reprend, dans une limite d'essais (#26).
    DeviceLost(String),
    /// Échec de la surface ou du GPU, hors des cas ci-dessus.
    Gpu(String),
}

impl RenderError {
    /// Vrai si la faute est celle du fils (annonce mensongère, fence jamais signalée) : le principal
    /// l'arrête. Faux si le poste est en cause : arrêter le fils n'y changerait rien.
    pub fn blames_child(&self) -> bool {
        matches!(
            self,
            RenderError::HandleRejected { .. }
                | RenderError::TextureMismatch { .. }
                | RenderError::FenceTimeout { .. }
                | RenderError::SlotOutOfPool { .. }
                | RenderError::PoolAlreadyImported
                | RenderError::InvalidAnnouncement(_)
        )
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RenderError::GpuSharingUnsupported(why) => {
                write!(f, "Ce GPU ne convient pas : il ne partage pas ses textures avec le décodeur ({why}).")
            }
            RenderError::AdapterMismatch { .. } => {
                write!(f, "Le décodeur utilise un autre GPU que l'affichage : lecture refusée.")
            }
            RenderError::HandleRejected { object, detail } => {
                write!(f, "Le décodeur a annoncé {object} de façon invalide ({detail}) : lecture arrêtée.")
            }
            RenderError::TextureMismatch { slot, field, announced, actual } => write!(
                f,
                "La texture {slot} ne correspond pas à l'annonce du décodeur ({field} : annoncé {announced}, réel {actual}) : lecture arrêtée."
            ),
            RenderError::FenceTimeout { waited, .. } => {
                write!(f, "Le décodeur n'a pas terminé une image en {} s : lecture arrêtée.", waited.as_secs_f32())
            }
            RenderError::SlotOutOfPool { slot, pool_len } => {
                write!(f, "Le décodeur a annoncé l'emplacement {slot}, hors du pool de {pool_len} : lecture arrêtée.")
            }
            RenderError::InvalidAnnouncement(why) => {
                write!(f, "Le décodeur a envoyé une annonce hors des limites ({why}) : lecture arrêtée.")
            }
            RenderError::PoolAlreadyImported => write!(f, "Le décodeur a annoncé un second pool : lecture arrêtée."),
            RenderError::NothingToShow => write!(f, "Aucune image à afficher."),
            RenderError::DeviceLost(why) => {
                write!(f, "Le GPU a été perdu ({why}) : rouvrez le fichier pour reprendre la lecture.")
            }
            RenderError::Gpu(why) => write!(f, "Erreur d'affichage : {why}."),
        }
    }
}

impl std::error::Error for RenderError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn les_fautes_du_fils_sont_distinguees_de_celles_du_poste() {
        let child = [
            RenderError::HandleRejected { object: SharedObject::Fence, detail: "x".into() },
            RenderError::TextureMismatch { slot: 0, field: "largeur", announced: "1".into(), actual: "2".into() },
            RenderError::FenceTimeout { fence_val: 1, waited: Duration::from_secs(2) },
            RenderError::SlotOutOfPool { slot: 9, pool_len: 5 },
            RenderError::PoolAlreadyImported,
            RenderError::InvalidAnnouncement("x".into()),
        ];
        assert!(child.iter().all(RenderError::blames_child));
        let host = [
            RenderError::GpuSharingUnsupported("WARP".into()),
            RenderError::AdapterMismatch { announced: 1, own: 2 },
            RenderError::DeviceLost("x".into()),
            RenderError::Gpu("x".into()),
            RenderError::NothingToShow,
        ];
        assert!(host.iter().all(|e| !e.blames_child()));
    }

    #[test]
    fn les_messages_sont_lisibles_et_sans_valeur_brute_du_fils() {
        // L'identifiant d'adaptateur n'apparaît pas dans le message affiché à l'utilisateur.
        let m = RenderError::AdapterMismatch { announced: 0xdead_beef, own: 0xcafe }.to_string();
        assert!(!m.contains("dead") && !m.contains("cafe"), "{m}");
        let m = RenderError::FenceTimeout { fence_val: 77, waited: Duration::from_secs(2) }.to_string();
        assert!(m.contains("2 s"), "{m}");
        for e in [RenderError::GpuSharingUnsupported("WARP".into()), RenderError::DeviceLost("détruit".into())] {
            assert!(e.to_string().ends_with('.'), "{e}");
        }
    }
}
