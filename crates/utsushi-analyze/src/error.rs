//! Erreurs de la sonde. Aucune variante ne porte de texte venu du fichier, de chemin ou de décalage :
//! le principal affiche un message lisible, sans code brut (C10).

use std::fmt;
use std::io;

use utsushi_ipc::ErrorCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    /// Erreur du système de fichiers ; seul le genre est conservé.
    Io(io::ErrorKind),
    /// Le fichier se termine avant la fin d'une boîte ou d'un en-tête attendus.
    Truncated,
    /// Le fichier ne commence pas par une boîte `ftyp` : ce n'est pas un MP4.
    NotMp4,
    /// Conteneur reconnu mais non pris en charge (Matroska ou WebM).
    UnsupportedContainer,
    /// Taille de boîte inférieure à son propre en-tête.
    InvalidBoxSize,
    /// La boîte annonce plus d'octets que son parent (ou le fichier) n'en contient.
    BoxOverflow,
    /// Une boîte est plus courte que les champs qu'on y lit.
    BoxTooShort,
    /// Une boîte qui ne doit apparaître qu'une fois (`mvhd`, `mdia`, `hdlr`, `minf`, et `stbl`/`stsd` d'une
    /// piste vidéo) est répétée : on refuse plutôt que de choisir une des deux en silence. En audio, la
    /// répétition rend seulement les métadonnées inconnues.
    DuplicateBox,
    /// Plus de `limits::MAX_BOXES` boîtes à examiner.
    TooManyBoxes,
    /// Plus de `limits::MAX_BYTES_READ` octets à lire.
    ReadBudgetExceeded,
    /// `moov` annonce plus de `limits::MAX_MOOV_SIZE` octets.
    MoovTooLarge,
    /// Profondeur d'imbrication EBML au-delà de `limits::MAX_EBML_DEPTH` (CF3).
    NestingTooDeep,
    /// Index (ex. `Cues`) dépassant `limits::MAX_INDEX_BYTES` ou `limits::MAX_INDEX_ENTRIES` (CF3).
    IndexTooLarge,
    /// Élément annonçant une taille au-delà du budget autorisé (CF3).
    ElementTooLarge,
    /// Pas de boîte `moov` : le fichier n'a pas de description des pistes.
    MissingMoov,
    /// `moov` sans `mvhd` : pas de durée.
    MissingMvhd,
    /// Version de `mvhd` autre que 0 et 1.
    UnsupportedMvhdVersion,
    /// Échelle de temps nulle : la durée n'a pas de sens.
    ZeroTimescale,
    /// Durée supérieure à `utsushi_ipc::limits::MAX_DURATION_MS`.
    DurationOutOfRange,
    /// Plus de `utsushi_ipc::limits::MAX_TRACKS` pistes.
    TooManyTracks,
    /// Piste vidéo dont la description de l'image (`stsd`) manque ou est illisible.
    MissingSampleEntry,
    /// Largeur ou hauteur au-delà de `utsushi_ipc::limits::MAX_DIMENSION`.
    DimensionOutOfRange,
    /// Une seule des deux dimensions est nulle.
    InvalidDimensions,
    /// Bloc `avcC` ou SPS H.264 incohérent, tronqué ou illisible.
    InvalidCodecConfig,
    /// Un SPS H.264 d'un MP4 ou MOV commence au-delà des `AVCC_PREFIX_LEN` premiers octets de `avcC` : non contrôlé.
    CodecConfigBeyondLimit,
    /// Chrominance autre que 4:2:0 (4:2:2, 4:4:4, monochrome) : non décodable.
    UnsupportedChroma,
    /// Profondeur de bits non prise en charge (ex. HEVC 12 bits ou profondeur asymétrique).
    UnsupportedBitDepth,
}

impl ProbeError {
    /// Code du contrat IPC correspondant : c'est tout ce que le principal reçoit (jamais de texte).
    pub fn code(self) -> ErrorCode {
        match self {
            ProbeError::Io(_) => ErrorCode::OpenFailed,
            ProbeError::NotMp4 | ProbeError::UnsupportedContainer | ProbeError::UnsupportedMvhdVersion => {
                ErrorCode::UnsupportedFormat
            }
            ProbeError::TooManyBoxes
            | ProbeError::ReadBudgetExceeded
            | ProbeError::MoovTooLarge
            | ProbeError::NestingTooDeep
            | ProbeError::IndexTooLarge
            | ProbeError::ElementTooLarge
            | ProbeError::DurationOutOfRange
            | ProbeError::TooManyTracks
            | ProbeError::CodecConfigBeyondLimit
            | ProbeError::DimensionOutOfRange => ErrorCode::LimitExceeded,
            ProbeError::Truncated
            | ProbeError::InvalidBoxSize
            | ProbeError::BoxOverflow
            | ProbeError::BoxTooShort
            | ProbeError::MissingMoov
            | ProbeError::MissingMvhd
            | ProbeError::DuplicateBox
            | ProbeError::ZeroTimescale
            | ProbeError::MissingSampleEntry
            | ProbeError::InvalidCodecConfig
            | ProbeError::InvalidDimensions => ErrorCode::CorruptMedia,
            ProbeError::UnsupportedChroma => ErrorCode::UnsupportedChroma,
            ProbeError::UnsupportedBitDepth => ErrorCode::UnsupportedBitDepth,
        }
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            ProbeError::Io(_) => "le fichier n'a pas pu être lu",
            ProbeError::NotMp4 => "ce fichier n'est pas un MP4",
            ProbeError::UnsupportedContainer => "ce conteneur n'est pas pris en charge",
            ProbeError::UnsupportedMvhdVersion => "cette version du format MP4 n'est pas prise en charge",
            ProbeError::TooManyBoxes
            | ProbeError::ReadBudgetExceeded
            | ProbeError::MoovTooLarge
            | ProbeError::NestingTooDeep
            | ProbeError::IndexTooLarge
            | ProbeError::ElementTooLarge
            | ProbeError::DurationOutOfRange
            | ProbeError::TooManyTracks
            | ProbeError::DimensionOutOfRange => "ce fichier dépasse les limites de lecture",
            ProbeError::CodecConfigBeyondLimit => {
                return write!(
                    f,
                    "ce fichier dépasse les limites de lecture : la configuration du codec H.264 dépasse {} octets",
                    crate::probe::AVCC_PREFIX_LEN
                );
            }
            ProbeError::Truncated
            | ProbeError::InvalidBoxSize
            | ProbeError::BoxOverflow
            | ProbeError::BoxTooShort
            | ProbeError::MissingMoov
            | ProbeError::MissingMvhd
            | ProbeError::DuplicateBox
            | ProbeError::ZeroTimescale
            | ProbeError::MissingSampleEntry
            | ProbeError::InvalidCodecConfig
            | ProbeError::InvalidDimensions => "ce fichier est abîmé ou incomplet",
            ProbeError::UnsupportedChroma => "cette chrominance vidéo n'est pas prise en charge",
            ProbeError::UnsupportedBitDepth => "cette profondeur de bits vidéo n'est pas prise en charge",
        };
        f.write_str(text)
    }
}

impl std::error::Error for ProbeError {}
