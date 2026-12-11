//! Les messages du contrat et leurs bornes. Aucun message ne porte de chemin (C14) : le seul texte est
//! le nom du décodeur, borné et limité à un alphabet sans séparateur de chemin.

use crate::error::IpcError;
use crate::limits::*;

/// Énumération à valeur sur un octet : refus de toute valeur inconnue au décodage.
macro_rules! wire_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant = $value),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub(crate) fn from_wire(value: u8) -> Option<Self> {
                match value {
                    $($value => Some($name::$variant),)+
                    _ => None,
                }
            }

            pub(crate) fn to_wire(self) -> u8 {
                self as u8
            }
        }
    };
}

wire_enum! {
    /// Famille d'un message, utilisée dans les erreurs et pour l'étiquette de la trame.
    Kind {
        Hello = 1,
        Open = 2,
        Probe = 3,
        PoolInit = 4,
        FrameReady = 5,
        FrameRelease = 6,
        Eos = 7,
        Error = 8,
    }
}

wire_enum! {
    /// Processus qui parle, annoncé dans la poignée de main.
    Role { Main = 1, Analyze = 2, Decode = 3 }
}

wire_enum! {
    /// Codec vidéo reconnu par la sonde (information, pas une promesse de lecture).
    Codec { Unknown = 0, H264 = 1, Hevc = 2, Av1 = 3, Vp9 = 4 }
}

wire_enum! {
    /// Matrice de couleur lue dans le flux ; `Unknown` laisse le principal appliquer son heuristique (C5).
    ColorMatrix { Unknown = 0, Bt601 = 1, Bt709 = 2 }
}

wire_enum! {
    /// Cause d'un échec annoncé par un fils : un code, jamais de texte (ni chemin ni nom de fichier).
    ErrorCode {
        OpenFailed = 1,
        UnsupportedFormat = 2,
        CorruptMedia = 3,
        GpuMismatch = 4,
        GpuSharingUnsupported = 5,
        LimitExceeded = 6,
        Internal = 7,
    }
}

/// Sonde du processus d'analyse : uniquement des champs numériques bornés (C19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeInfo {
    pub duration_ms: u64,
    /// 0 avec `height` à 0 : pas de piste vidéo.
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    pub tracks: u8,
}

/// Annonce du pool de textures partagées par le processus de décodage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolInit {
    pub epoch: u32,
    /// Identifiant de l'adaptateur graphique (comparé par le principal au sien, C12).
    pub luid: u64,
    pub width: u32,
    pub height: u32,
    pub matrix: ColorMatrix,
    pub full_range: bool,
    /// Poignées de textures, une par emplacement : valeurs numériques sans usage à ce niveau.
    pub handles: Vec<u64>,
    pub fence: u64,
    /// Nom du décodeur, pour le diagnostic seulement.
    pub decoder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Poignée de main. La version est toujours [`crate::PROTOCOL_VERSION`] : un autre numéro n'est
    /// pas représentable et est refusé au décodage.
    Hello {
        role: Role,
    },
    /// Principal vers fils. `file_handle` est la valeur de la poignée de fichier, déjà dupliquée dans
    /// le processus du fils (jamais un chemin). Renvoyé avec une époque supérieure : seek.
    Open {
        epoch: u32,
        file_handle: u64,
        start_us: i64,
    },
    /// Analyse vers principal : résultat de la sonde.
    Probe(ProbeInfo),
    PoolInit(PoolInit),
    FrameReady {
        epoch: u32,
        slot: u32,
        fence_val: u64,
        pts_us: i64,
    },
    /// Principal vers décodage : rend l'emplacement (`fence_val` est celle du `FrameReady` correspondant).
    FrameRelease {
        epoch: u32,
        slot: u32,
        fence_val: u64,
    },
    Eos {
        epoch: u32,
    },
    /// Fils vers principal : échec, terminal pour la session.
    Error {
        code: ErrorCode,
    },
}

impl Message {
    pub fn kind(&self) -> Kind {
        match self {
            Message::Hello { .. } => Kind::Hello,
            Message::Open { .. } => Kind::Open,
            Message::Probe(_) => Kind::Probe,
            Message::PoolInit(_) => Kind::PoolInit,
            Message::FrameReady { .. } => Kind::FrameReady,
            Message::FrameRelease { .. } => Kind::FrameRelease,
            Message::Eos { .. } => Kind::Eos,
            Message::Error { .. } => Kind::Error,
        }
    }

    /// Vérifie les bornes de chaque champ. Appelée à l'encodage, au décodage et par l'automate.
    pub fn validate(&self) -> Result<(), IpcError> {
        match self {
            Message::Hello { .. } | Message::Eos { .. } | Message::Error { .. } => Ok(()),
            Message::Open { file_handle, start_us, .. } => {
                check(is_handle(*file_handle), "file_handle")?;
                check((0..=MAX_POSITION_US).contains(start_us), "start_us")
            }
            Message::Probe(p) => {
                check(p.duration_ms <= MAX_DURATION_MS, "duration_ms")?;
                check(p.width <= MAX_DIMENSION, "width")?;
                check(p.height <= MAX_DIMENSION, "height")?;
                check((p.width == 0) == (p.height == 0), "height")?;
                check(p.tracks <= MAX_TRACKS, "tracks")
            }
            Message::PoolInit(p) => validate_pool(p),
            Message::FrameReady { slot, fence_val, pts_us, .. } => {
                check((*slot as usize) < MAX_POOL_SLOTS, "slot")?;
                check(*fence_val != 0, "fence_val")?;
                check((-MAX_POSITION_US..=MAX_POSITION_US).contains(pts_us), "pts_us")
            }
            Message::FrameRelease { slot, fence_val, .. } => {
                check((*slot as usize) < MAX_POOL_SLOTS, "slot")?;
                check(*fence_val != 0, "fence_val")
            }
        }
    }
}

fn validate_pool(p: &PoolInit) -> Result<(), IpcError> {
    check((1..=MAX_DIMENSION).contains(&p.width), "width")?;
    check((1..=MAX_DIMENSION).contains(&p.height), "height")?;
    check((1..=MAX_POOL_SLOTS).contains(&p.handles.len()), "handles")?;
    check(p.handles.iter().all(|h| is_handle(*h)), "handles")?;
    check(is_handle(p.fence), "fence")?;
    // Toutes les poignées sont distinctes (au plus 17 : comparaison directe, sans allocation).
    for (i, a) in p.handles.iter().enumerate() {
        check(!p.handles[i + 1..].contains(a), "handles")?;
    }
    check(!p.handles.contains(&p.fence), "fence")?;
    check(is_decoder_name(&p.decoder), "decoder")
}

fn check(ok: bool, field: &'static str) -> Result<(), IpcError> {
    if ok { Ok(()) } else { Err(IpcError::InvalidField(field)) }
}

/// Une poignée Windows tient sur 32 bits significatifs, que le fils étend par zéro (jamais par signe).
/// 0 est invalide, et `u32::MAX` aussi : c'est INVALID_HANDLE_VALUE (-1) tronqué à 32 bits.
fn is_handle(value: u64) -> bool {
    (1..u32::MAX as u64).contains(&value)
}

/// Lettres, chiffres, espace et `. _ - ( ) +` : aucun séparateur de chemin (`\`, `/`, `:`), aucun contrôle.
pub(crate) fn is_decoder_name(name: &str) -> bool {
    (1..=MAX_DECODER_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-' | b'(' | b')' | b'+'))
}
