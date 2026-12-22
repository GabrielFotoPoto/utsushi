//! Démultiplexeurs maison bornés de `utsushi-analyze` (0 `unsafe`, zéro dépendance).
//!
//! Produit des paquets vidéo bornés (`DemuxPacket`) et la configuration de piste (`VideoTrackConfig`)
//! destinés au canal de paquets F.2a (`utsushi-analyze` -> `utsushi-decode`).

pub mod avi;
pub mod mkv;

use std::fmt;
use std::io;

use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Rotation, Sar};

/// Configuration de la piste vidéo sélectionnée par le démultiplexeur (alignée sur `StreamInit` F.2a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTrackConfig {
    /// Codec vidéo pris en charge (`Codec::H264` ou `Codec::Hevc`).
    pub codec: Codec,
    /// Largeur en pixels (1..=`utsushi_ipc::limits::MAX_DIMENSION`).
    pub width: u32,
    /// Hauteur en pixels (1..=`utsushi_ipc::limits::MAX_DIMENSION`).
    pub height: u32,
    /// Durée annoncée en microsecondes (0 si inconnue).
    pub duration_us: u64,
    /// Matrice colorimétrique (`ColorMatrix::Unknown` si absente).
    pub matrix: ColorMatrix,
    /// Plage complète (`true`) ou limitée (`false`).
    pub full_range: bool,
    /// Rapport d'aspect des pixels (`None` si 1:1 ou absent).
    pub sar: Option<Sar>,
    /// Rotation de l'image.
    pub rotation: Rotation,
    /// Données d'initialisation du décodeur (`avcC` ou `hvcC`, <= 64 Kio).
    pub codec_private: Vec<u8>,
}

/// Paquet vidéo élémentaire produit par le démultiplexeur (aligné sur `VideoPacket` F.2a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemuxPacket {
    /// Horodatage de présentation (PTS) en microsecondes.
    pub pts_us: i64,
    /// Horodatage de décodage (DTS) en microsecondes (`None` en MKV).
    pub dts_us: Option<i64>,
    /// Indique une image clé (point d'accès aléatoire).
    pub is_keyframe: bool,
    /// Indique une discontinuité (premier paquet après un `seek`).
    pub discontinuity: bool,
    /// Charge utile du paquet (<= 16 Mio, préfixe `header stripping` déjà appliqué).
    pub data: Vec<u8>,
}

/// Erreur typée du démultiplexeur. Ne contient jamais de chemin ni de texte issu du fichier (C10, C29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemuxError {
    /// Erreur d'entrée/sortie ; seul le genre est conservé.
    Io(io::ErrorKind),
    /// Fin de fichier inattendue ou flux tronqué.
    Truncated,
    /// Conteneur non reconnu ou non pris en charge (ex. WebM, autre `DocType`).
    UnsupportedContainer,
    /// Codec vidéo absent ou non pris en charge (seuls H.264 et HEVC sont couverts en F.2).
    UnsupportedCodec,
    /// Profil ou option codec hors perimetre (ex. MPEG-4 Part 2 QPel, GMC, entrelace).
    UnsupportedProfile,
    /// Compression (`zlib`/bzlib/lzo), chiffrement ou encodage non autorisé sur la piste vidéo.
    UnsupportedEncoding,
    /// Lacing MKV détecté sur la piste vidéo (refusé en F.2c).
    UnsupportedLacing,
    /// Structure EBML ou bloc malformé (taille invalide, débordement, boucle).
    MalformedData,
    /// Profondeur d'imbrication supérieure à `limits::MAX_EBML_DEPTH` (32).
    NestingTooDeep,
    /// Nombre de pistes supérieur à `utsushi_ipc::limits::MAX_TRACKS` (64).
    TooManyTracks,
    /// Index (`Cues`) dépassant `limits::MAX_INDEX_BYTES` (8 Mio) ou `limits::MAX_INDEX_ENTRIES` (100 000).
    IndexTooLarge,
    /// Paquet vidéo dépassant `limits::MAX_VIDEO_PACKET_BYTES` (16 Mio).
    PacketTooLarge,
    /// `CodecPrivate` dépassant `limits::MAX_CODEC_PRIVATE_BYTES` (64 Kio).
    CodecPrivateTooLarge,
    /// Préfixe `header stripping` dépassant `limits::MAX_HEADER_STRIP_BYTES` (64 octets).
    HeaderStripTooLarge,
    /// Budget d'éléments ou taille d'élément dépassé.
    LimitExceeded,
    /// Dimensions vidéo nulles ou supérieures à `utsushi_ipc::limits::MAX_DIMENSION`.
    InvalidDimensions,
    /// Échelle de temps nulle ou horodatage hors bornes.
    InvalidTimestamp,
    /// Aucune piste vidéo exploitable dans le conteneur.
    NoVideoTrack,
    /// Lecture annulée par l'appelant.
    Cancelled,
}

impl DemuxError {
    /// Code du contrat IPC correspondant (aucun texte brut n'est transmis au principal).
    pub fn code(self) -> ErrorCode {
        match self {
            DemuxError::Io(_) | DemuxError::Cancelled => ErrorCode::OpenFailed,
            DemuxError::UnsupportedContainer
            | DemuxError::UnsupportedCodec
            | DemuxError::UnsupportedEncoding
            | DemuxError::UnsupportedLacing
            | DemuxError::NoVideoTrack => ErrorCode::UnsupportedFormat,
            DemuxError::UnsupportedProfile => ErrorCode::UnsupportedProfile,
            DemuxError::NestingTooDeep
            | DemuxError::TooManyTracks
            | DemuxError::IndexTooLarge
            | DemuxError::PacketTooLarge
            | DemuxError::CodecPrivateTooLarge
            | DemuxError::HeaderStripTooLarge
            | DemuxError::LimitExceeded => ErrorCode::LimitExceeded,
            DemuxError::Truncated
            | DemuxError::MalformedData
            | DemuxError::InvalidDimensions
            | DemuxError::InvalidTimestamp => ErrorCode::CorruptMedia,
        }
    }
}

impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            DemuxError::Io(_) => "le fichier n'a pas pu être lu",
            DemuxError::Cancelled => "la lecture a été annulée",
            DemuxError::UnsupportedContainer => "ce conteneur n'est pas pris en charge",
            DemuxError::UnsupportedCodec | DemuxError::NoVideoTrack => "aucune piste vidéo prise en charge",
            DemuxError::UnsupportedProfile => "ce profil video n'est pas pris en charge",
            DemuxError::UnsupportedEncoding => "cet encodage de piste vidéo n'est pas pris en charge",
            DemuxError::UnsupportedLacing => "l'entrelacement vidéo MKV n'est pas pris en charge",
            DemuxError::NestingTooDeep
            | DemuxError::TooManyTracks
            | DemuxError::IndexTooLarge
            | DemuxError::PacketTooLarge
            | DemuxError::CodecPrivateTooLarge
            | DemuxError::HeaderStripTooLarge
            | DemuxError::LimitExceeded => "ce fichier dépasse les limites de lecture",
            DemuxError::Truncated
            | DemuxError::MalformedData
            | DemuxError::InvalidDimensions
            | DemuxError::InvalidTimestamp => "ce fichier est abîmé ou incomplet",
        };
        f.write_str(text)
    }
}

impl std::error::Error for DemuxError {}

impl From<io::Error> for DemuxError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::UnexpectedEof => DemuxError::Truncated,
            io::ErrorKind::Interrupted => DemuxError::Cancelled,
            kind => DemuxError::Io(kind),
        }
    }
}
