//! Contrat du canal de paquets v2 (`utsushi-analyze` -> `utsushi-decode`, sous-lot F.2a / F.6b).
//!
//! Distinct du tube de contrôle (plafonné à 256 octets hors `Probe`), ce canal transporte les paquets
//! vidéo compressés (`avcC`/`hvcC` length-prefixed, ou flux élémentaire MPEG-4 Part 2) directement du
//! démultiplexeur vers le décodeur (#16).
//! Format binaire : `[longueur u32][étiquette u8][charge]`, entiers petit-boutiens, marqueur `UTPK`,
//! version exacte `2` sans négociation (D11). Zéro `unsafe`, zéro allocation avant vérification des bornes.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};

use crate::limits::{MAX_DIMENSION, MAX_POSITION_US};
use crate::message::{Codec, ColorMatrix, ErrorCode, Role, Rotation, Sar};

/// Marqueur de la poignée de main du canal paquets (distinct de `UTSU` du tube de contrôle).
pub const PACKET_MAGIC: [u8; 4] = *b"UTPK";

/// Version exacte du canal de paquets (sans négociation, D11).
pub const PACKET_PROTOCOL_VERSION: u16 = 2;

/// Taille maximale de `CodecPrivate` (`avcC` / `hvcC`) : 64 Kio.
pub const MAX_CODEC_PRIVATE_LEN: usize = 64 * 1024;

/// Taille maximale d'un paquet vidéo compressé : 16 Mio.
pub const MAX_VIDEO_PACKET_LEN: usize = 16 * 1024 * 1024;

/// Nombre maximal de paquets vidéo en file (contre-pression et plafond côté décodeur).
pub const MAX_PACKET_QUEUE_ITEMS: usize = 64;

/// Volume maximal de paquets vidéo en file : 32 Mio.
pub const MAX_PACKET_QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// Taille maximale d'une trame de contrôle sur le canal paquets (`Hello`, `Eos`, `Cancel`, `Credit`, `Error`).
pub const MAX_PACKET_CONTROL_FRAME_LEN: usize = 64;

/// Taille fixe de l'en-tête `StreamInit` après l'étiquette :
/// epoch(4) + codec(1) + width(4) + height(4) + matrix(1) + full_range(1) + sar(4) + rotation(1) + len(4) = 24.
const STREAM_INIT_HEADER_LEN: usize = 24;

/// Taille fixe de l'en-tête `VideoPacket` après l'étiquette :
/// epoch(4) + pts_us(8) + dts_us(8) + flags(1) + len(4) = 25.
const VIDEO_PACKET_HEADER_LEN: usize = 25;

/// Taille maximale d'une trame `StreamInit` (étiquette + en-tête + `CodecPrivate` de 64 Kio).
pub const MAX_STREAM_INIT_FRAME_LEN: usize = 1 + STREAM_INIT_HEADER_LEN + MAX_CODEC_PRIVATE_LEN;

/// Taille maximale d'une trame `VideoPacket` (étiquette + en-tête + paquet de 16 Mio).
pub const MAX_VIDEO_PACKET_FRAME_LEN: usize = 1 + VIDEO_PACKET_HEADER_LEN + MAX_VIDEO_PACKET_LEN;

const FLAG_KEYFRAME: u8 = 0x01;
const FLAG_DISCONTINUITY: u8 = 0x02;
const FLAG_HAS_DTS: u8 = 0x04;
const VALID_FLAGS_MASK: u8 = FLAG_KEYFRAME | FLAG_DISCONTINUITY | FLAG_HAS_DTS;

/// Étiquette d'un message du canal de paquets v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketKind {
    Hello = 1,
    StreamInit = 2,
    VideoPacket = 3,
    Eos = 4,
    Cancel = 5,
    Credit = 6,
    Error = 7,
}

impl PacketKind {
    pub fn from_wire(value: u8) -> Option<PacketKind> {
        match value {
            1 => Some(PacketKind::Hello),
            2 => Some(PacketKind::StreamInit),
            3 => Some(PacketKind::VideoPacket),
            4 => Some(PacketKind::Eos),
            5 => Some(PacketKind::Cancel),
            6 => Some(PacketKind::Credit),
            7 => Some(PacketKind::Error),
            _ => None,
        }
    }

    pub fn to_wire(self) -> u8 {
        self as u8
    }

    /// Borne maximale de trame (étiquette et charge) pour ce type de message.
    pub fn max_frame_len(self) -> usize {
        match self {
            PacketKind::Hello | PacketKind::Eos | PacketKind::Cancel | PacketKind::Credit | PacketKind::Error => {
                MAX_PACKET_CONTROL_FRAME_LEN
            }
            PacketKind::StreamInit => MAX_STREAM_INIT_FRAME_LEN,
            PacketKind::VideoPacket => MAX_VIDEO_PACKET_FRAME_LEN,
        }
    }
}

/// Configuration de flux envoyée par `utsushi-analyze` au démarrage ou après un seek.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInit {
    pub epoch: u32,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub matrix: ColorMatrix,
    pub full_range: bool,
    pub sar: Option<Sar>,
    pub rotation: Rotation,
    /// Bloc `avcC` (H.264) ou `hvcC` (HEVC), de 1 à 64 Kio.
    pub codec_private: Vec<u8>,
}

/// Paquet vidéo compressé (format length-prefixed `avcC`/`hvcC`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPacket {
    pub epoch: u32,
    pub pts_us: i64,
    pub dts_us: Option<i64>,
    pub is_keyframe: bool,
    pub discontinuity: bool,
    /// Charge compressée, de 1 à 16 Mio.
    pub data: Vec<u8>,
}

/// Message du canal de paquets v1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacketMessage {
    Hello { role: Role },
    StreamInit(StreamInit),
    VideoPacket(VideoPacket),
    Eos { epoch: u32 },
    Cancel { epoch: u32 },
    Credit { epoch: u32, packets: u32, bytes: u32 },
    Error { code: ErrorCode },
}

impl PacketMessage {
    pub fn kind(&self) -> PacketKind {
        match self {
            PacketMessage::Hello { .. } => PacketKind::Hello,
            PacketMessage::StreamInit(_) => PacketKind::StreamInit,
            PacketMessage::VideoPacket(_) => PacketKind::VideoPacket,
            PacketMessage::Eos { .. } => PacketKind::Eos,
            PacketMessage::Cancel { .. } => PacketKind::Cancel,
            PacketMessage::Credit { .. } => PacketKind::Credit,
            PacketMessage::Error { .. } => PacketKind::Error,
        }
    }

    /// Volume en octets comptabilisé dans la file bornée (tous types de trames).
    pub fn queued_bytes(&self) -> usize {
        match self {
            PacketMessage::VideoPacket(p) => p.data.len(),
            PacketMessage::StreamInit(s) => s.codec_private.len(),
            PacketMessage::Hello { .. }
            | PacketMessage::Eos { .. }
            | PacketMessage::Cancel { .. }
            | PacketMessage::Credit { .. }
            | PacketMessage::Error { .. } => 0,
        }
    }

    /// Valide tous les champs contre les bornes du contrat v1 (utilisé à l'encodage, au décodage et en session).
    pub fn validate(&self) -> Result<(), PacketError> {
        match self {
            PacketMessage::Hello { role } => {
                if !matches!(role, Role::Analyze | Role::Decode) {
                    return Err(PacketError::InvalidField("role"));
                }
            }
            PacketMessage::StreamInit(init) => {
                if !matches!(init.codec, Codec::H264 | Codec::Hevc | Codec::Mpeg4Part2) {
                    return Err(PacketError::InvalidField("codec"));
                }
                if init.width == 0 || init.width > MAX_DIMENSION {
                    return Err(PacketError::InvalidField("width"));
                }
                if init.height == 0 || init.height > MAX_DIMENSION {
                    return Err(PacketError::InvalidField("height"));
                }
                if let Some(sar) = init.sar
                    && !sar.is_valid()
                {
                    return Err(PacketError::InvalidField("sar"));
                }
                if init.codec_private.is_empty() {
                    return Err(PacketError::InvalidField("codec_private"));
                }
                if init.codec_private.len() > MAX_CODEC_PRIVATE_LEN {
                    return Err(PacketError::FrameTooLarge {
                        len: 1 + STREAM_INIT_HEADER_LEN + init.codec_private.len(),
                        max: MAX_STREAM_INIT_FRAME_LEN,
                    });
                }
            }
            PacketMessage::VideoPacket(pkt) => {
                if !(-MAX_POSITION_US..=MAX_POSITION_US).contains(&pkt.pts_us) {
                    return Err(PacketError::InvalidField("pts_us"));
                }
                if let Some(dts) = pkt.dts_us
                    && !(-MAX_POSITION_US..=MAX_POSITION_US).contains(&dts)
                {
                    return Err(PacketError::InvalidField("dts_us"));
                }
                if pkt.data.is_empty() {
                    return Err(PacketError::InvalidField("data"));
                }
                if pkt.data.len() > MAX_VIDEO_PACKET_LEN {
                    return Err(PacketError::FrameTooLarge {
                        len: 1 + VIDEO_PACKET_HEADER_LEN + pkt.data.len(),
                        max: MAX_VIDEO_PACKET_FRAME_LEN,
                    });
                }
            }
            PacketMessage::Credit { packets, bytes, .. } => {
                if *packets == 0 || (*packets as usize) > MAX_PACKET_QUEUE_ITEMS {
                    return Err(PacketError::InvalidField("packets"));
                }
                if *bytes == 0 || (*bytes as usize) > MAX_PACKET_QUEUE_BYTES {
                    return Err(PacketError::InvalidField("bytes"));
                }
            }
            PacketMessage::Eos { .. } | PacketMessage::Cancel { .. } | PacketMessage::Error { .. } => {}
        }
        Ok(())
    }
}

/// État de l'automate de réception côté `utsushi-decode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketState {
    AwaitHello,
    AwaitStreamInit,
    Streaming,
    EndOfStream,
    Closed,
}

/// Erreur typée du canal de paquets v1 (aucun texte libre ni chemin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PacketError {
    Io(io::ErrorKind),
    Truncated,
    EmptyFrame,
    FrameTooLarge { len: usize, max: usize },
    UnknownTag(u8),
    BadMagic,
    UnsupportedVersion(u16),
    TrailingBytes(PacketKind),
    InvalidField(&'static str),
    RoleMismatch,
    OutOfSequence { message: PacketKind, state: PacketState },
    WrongDirection(PacketKind),
    EpochMismatch { expected: u32, got: u32 },
    EpochNotIncreasing { current: u32, got: u32 },
    QueueLimitExceeded { queued_packets: usize, queued_bytes: usize },
    InvalidNalu,
    Closed,
    Cancelled,
}

impl PacketError {
    /// Indique une incompatibilité de contrat (version différente de v1 ou marqueur faux).
    pub fn is_incompatible(&self) -> bool {
        matches!(self, PacketError::BadMagic | PacketError::UnsupportedVersion(_))
    }

    /// Traduit l'erreur en code du contrat de contrôle (`ErrorCode`).
    pub fn to_error_code(&self) -> ErrorCode {
        match self {
            PacketError::FrameTooLarge { .. } | PacketError::QueueLimitExceeded { .. } => ErrorCode::LimitExceeded,
            PacketError::Io(_) | PacketError::Closed | PacketError::Cancelled => ErrorCode::Internal,
            PacketError::BadMagic | PacketError::UnsupportedVersion(_) => ErrorCode::Internal,
            PacketError::Truncated
            | PacketError::EmptyFrame
            | PacketError::UnknownTag(_)
            | PacketError::TrailingBytes(_)
            | PacketError::InvalidField(_)
            | PacketError::RoleMismatch
            | PacketError::OutOfSequence { .. }
            | PacketError::WrongDirection(_)
            | PacketError::EpochMismatch { .. }
            | PacketError::EpochNotIncreasing { .. }
            | PacketError::InvalidNalu => ErrorCode::CorruptMedia,
        }
    }
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PacketError::Io(kind) => write!(f, "erreur de communication paquets ({kind})"),
            PacketError::Truncated => f.write_str("trame paquet tronquée"),
            PacketError::EmptyFrame => f.write_str("trame paquet vide"),
            PacketError::FrameTooLarge { len, max } => write!(f, "trame paquet trop grande ({len} > {max})"),
            PacketError::UnknownTag(tag) => write!(f, "étiquette paquet inconnue ({tag})"),
            PacketError::BadMagic => f.write_str("marqueur de canal paquets invalide"),
            PacketError::UnsupportedVersion(v) => write!(f, "version de canal paquets non prise en charge ({v})"),
            PacketError::TrailingBytes(kind) => write!(f, "octets en trop dans {kind:?}"),
            PacketError::InvalidField(name) => write!(f, "champ paquet invalide : {name}"),
            PacketError::RoleMismatch => f.write_str("rôle inattendu sur le canal paquets"),
            PacketError::OutOfSequence { message, state } => {
                write!(f, "message {message:?} hors séquence (état {state:?})")
            }
            PacketError::WrongDirection(kind) => write!(f, "message {kind:?} dans le mauvais sens"),
            PacketError::EpochMismatch { expected, got } => write!(f, "époque paquet {got} au lieu de {expected}"),
            PacketError::EpochNotIncreasing { current, got } => {
                write!(f, "époque paquet {got} non supérieure à {current}")
            }
            PacketError::QueueLimitExceeded { queued_packets, queued_bytes } => {
                write!(f, "file de paquets dépassée ({queued_packets} paquets, {queued_bytes} octets)")
            }
            PacketError::InvalidNalu => f.write_str("préfixe de longueur NALU invalide"),
            PacketError::Closed => f.write_str("canal de paquets fermé"),
            PacketError::Cancelled => f.write_str("canal de paquets annulé"),
        }
    }
}

impl std::error::Error for PacketError {}

/// Valide `msg` puis ajoute sa trame complète (préfixe de longueur compris) à `out`.
pub fn encode_packet_frame(msg: &PacketMessage, out: &mut Vec<u8>) -> Result<(), PacketError> {
    msg.validate()?;
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.push(msg.kind().to_wire());
    match msg {
        PacketMessage::Hello { role } => {
            out.extend_from_slice(&PACKET_MAGIC);
            out.extend_from_slice(&PACKET_PROTOCOL_VERSION.to_le_bytes());
            out.push(role.to_wire());
        }
        PacketMessage::StreamInit(init) => {
            out.extend_from_slice(&init.epoch.to_le_bytes());
            out.push(init.codec.to_wire());
            out.extend_from_slice(&init.width.to_le_bytes());
            out.extend_from_slice(&init.height.to_le_bytes());
            out.push(init.matrix.to_wire());
            out.push(u8::from(init.full_range));
            let (sar_num, sar_den) = init.sar.map_or((0u16, 0u16), |s| (s.num, s.den));
            out.extend_from_slice(&sar_num.to_le_bytes());
            out.extend_from_slice(&sar_den.to_le_bytes());
            out.push(init.rotation.to_wire());
            out.extend_from_slice(&(init.codec_private.len() as u32).to_le_bytes());
            out.extend_from_slice(&init.codec_private);
        }
        PacketMessage::VideoPacket(pkt) => {
            out.extend_from_slice(&pkt.epoch.to_le_bytes());
            out.extend_from_slice(&pkt.pts_us.to_le_bytes());
            out.extend_from_slice(&pkt.dts_us.unwrap_or(0).to_le_bytes());
            let mut flags = 0u8;
            if pkt.is_keyframe {
                flags |= FLAG_KEYFRAME;
            }
            if pkt.discontinuity {
                flags |= FLAG_DISCONTINUITY;
            }
            if pkt.dts_us.is_some() {
                flags |= FLAG_HAS_DTS;
            }
            out.push(flags);
            out.extend_from_slice(&(pkt.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&pkt.data);
        }
        PacketMessage::Eos { epoch } | PacketMessage::Cancel { epoch } => {
            out.extend_from_slice(&epoch.to_le_bytes());
        }
        PacketMessage::Credit { epoch, packets, bytes } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&packets.to_le_bytes());
            out.extend_from_slice(&bytes.to_le_bytes());
        }
        PacketMessage::Error { code } => out.push(code.to_wire()),
    }
    let len = out.len() - start - 4;
    debug_assert!(len <= msg.kind().max_frame_len());
    out[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(())
}

/// Décode et valide une trame complète (étiquette + charge, hors préfixe de longueur).
pub fn decode_packet_frame(frame: &[u8]) -> Result<PacketMessage, PacketError> {
    if frame.is_empty() {
        return Err(PacketError::EmptyFrame);
    }
    let kind = PacketKind::from_wire(frame[0]).ok_or(PacketError::UnknownTag(frame[0]))?;
    let max_len = kind.max_frame_len();
    if frame.len() > max_len {
        return Err(PacketError::FrameTooLarge { len: frame.len(), max: max_len });
    }
    let mut r = Cursor(&frame[1..]);
    let msg = match kind {
        PacketKind::Hello => {
            if r.take(4)? != PACKET_MAGIC {
                return Err(PacketError::BadMagic);
            }
            let version = r.u16()?;
            if version != PACKET_PROTOCOL_VERSION {
                return Err(PacketError::UnsupportedVersion(version));
            }
            let role = Role::from_wire(r.u8()?).ok_or(PacketError::InvalidField("role"))?;
            PacketMessage::Hello { role }
        }
        PacketKind::StreamInit => {
            let epoch = r.u32()?;
            let codec = Codec::from_wire(r.u8()?).ok_or(PacketError::InvalidField("codec"))?;
            let width = r.u32()?;
            let height = r.u32()?;
            let matrix = ColorMatrix::from_wire(r.u8()?).ok_or(PacketError::InvalidField("matrix"))?;
            let full_range = match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(PacketError::InvalidField("full_range")),
            };
            let sar = match (r.u16()?, r.u16()?) {
                (0, 0) => None,
                (num, den) => Some(Sar::new(num, den).ok_or(PacketError::InvalidField("sar"))?),
            };
            let rotation = Rotation::from_wire(r.u8()?).ok_or(PacketError::InvalidField("rotation"))?;
            let priv_len = r.u32()? as usize;
            if priv_len > MAX_CODEC_PRIVATE_LEN {
                return Err(PacketError::FrameTooLarge {
                    len: 1 + STREAM_INIT_HEADER_LEN + priv_len,
                    max: MAX_STREAM_INIT_FRAME_LEN,
                });
            }
            if priv_len != r.remaining() {
                return Err(if priv_len > r.remaining() {
                    PacketError::Truncated
                } else {
                    PacketError::TrailingBytes(PacketKind::StreamInit)
                });
            }
            let codec_private = r.take(priv_len)?.to_vec();
            PacketMessage::StreamInit(StreamInit {
                epoch,
                codec,
                width,
                height,
                matrix,
                full_range,
                sar,
                rotation,
                codec_private,
            })
        }
        PacketKind::VideoPacket => {
            let epoch = r.u32()?;
            let pts_us = r.i64()?;
            let raw_dts = r.i64()?;
            let flags = r.u8()?;
            if flags & !VALID_FLAGS_MASK != 0 {
                return Err(PacketError::InvalidField("flags"));
            }
            let has_dts = flags & FLAG_HAS_DTS != 0;
            if !has_dts && raw_dts != 0 {
                return Err(PacketError::InvalidField("dts_us"));
            }
            let data_len = r.u32()? as usize;
            if data_len > MAX_VIDEO_PACKET_LEN {
                return Err(PacketError::FrameTooLarge {
                    len: 1 + VIDEO_PACKET_HEADER_LEN + data_len,
                    max: MAX_VIDEO_PACKET_FRAME_LEN,
                });
            }
            if data_len != r.remaining() {
                return Err(if data_len > r.remaining() {
                    PacketError::Truncated
                } else {
                    PacketError::TrailingBytes(PacketKind::VideoPacket)
                });
            }
            let data = r.take(data_len)?.to_vec();
            PacketMessage::VideoPacket(VideoPacket {
                epoch,
                pts_us,
                dts_us: has_dts.then_some(raw_dts),
                is_keyframe: flags & FLAG_KEYFRAME != 0,
                discontinuity: flags & FLAG_DISCONTINUITY != 0,
                data,
            })
        }
        PacketKind::Eos => PacketMessage::Eos { epoch: r.u32()? },
        PacketKind::Cancel => PacketMessage::Cancel { epoch: r.u32()? },
        PacketKind::Credit => PacketMessage::Credit { epoch: r.u32()?, packets: r.u32()?, bytes: r.u32()? },
        PacketKind::Error => {
            PacketMessage::Error { code: ErrorCode::from_wire(r.u8()?).ok_or(PacketError::InvalidField("code"))? }
        }
    };
    if !r.is_empty() {
        return Err(PacketError::TrailingBytes(kind));
    }
    msg.validate()?;
    Ok(msg)
}

/// Écrit une trame complète puis vide le tampon du flux.
pub fn write_packet_message(w: &mut impl Write, msg: &PacketMessage) -> Result<(), PacketError> {
    let mut frame = Vec::new();
    encode_packet_frame(msg, &mut frame)?;
    w.write_all(&frame).map_err(io_error)?;
    w.flush().map_err(io_error)
}

/// Extrait la longueur des préfixes NALU (1, 2 ou 4 octets) depuis un bloc `avcC` ou `hvcC`.
/// Pour `Codec::Mpeg4Part2`, renvoie `Some(0)` (flux élémentaire brut sans préfixe de longueur NALU)
/// dès lors que `codec_private` est non vide, afin de distinguer un flux initialisé d'un canal avant `StreamInit`.
pub fn nal_length_size_from_codec_private(codec: Codec, codec_private: &[u8]) -> Option<usize> {
    if codec == Codec::Mpeg4Part2 {
        return (!codec_private.is_empty()).then_some(0);
    }
    let raw = match codec {
        Codec::H264 => *codec_private.get(4)? & 0x03,
        Codec::Hevc => *codec_private.get(21)? & 0x03,
        _ => return None,
    };
    let n = usize::from(raw) + 1;
    matches!(n, 1 | 2 | 4).then_some(n)
}

/// Lit un message du canal paquets v1 (`Ok(None)` sur fin de flux propre entre deux trames).
/// Contrôle la longueur et l'étiquette avant toute allocation.
pub fn read_packet_message(r: &mut impl Read) -> Result<Option<PacketMessage>, PacketError> {
    read_packet_message_validated(r, MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES, None)
}

/// Comme [`read_packet_message`], mais borne tous les types de trames contre les places restantes
/// (`remaining_items`) et le budget mémoire restant (`remaining_bytes`) avant toute allocation.
pub fn read_packet_message_bounded(
    r: &mut impl Read,
    remaining_items: usize,
    remaining_bytes: usize,
) -> Result<Option<PacketMessage>, PacketError> {
    read_packet_message_validated(r, remaining_items, remaining_bytes, None)
}

/// Comme [`read_packet_message_bounded`], et selon `nal_length_size` :
/// - `Some(1 | 2 | 4)` (H.264/HEVC) : valide toute la structure NALU (tailles et préfixes) avant d'allouer le paquet ;
/// - `Some(0)` (MPEG-4 Part 2) : flux élémentaire brut sans préfixe de longueur NALU (`data_len` borné contre
///   `MAX_VIDEO_PACKET_LEN` et `remaining_bytes` avant allocation) ;
/// - `None` : utilisé sans `scratch` pour la lecture libre, ou avec `scratch` pour refuser (`OutOfSequence`)
///   tout `VideoPacket` reçu avant `StreamInit` ou après `Cancel`.
pub fn read_packet_message_validated(
    r: &mut impl Read,
    remaining_items: usize,
    remaining_bytes: usize,
    nal_length_size: Option<usize>,
) -> Result<Option<PacketMessage>, PacketError> {
    read_packet_message_inner(r, None, || (remaining_items, remaining_bytes), nal_length_size)
}

/// Comme [`read_packet_message_validated`], avec un tampon réutilisable fourni par l'appelant pour
/// valider les paquets dépassant le tampon pile (64 Kio) sans aucune allocation tas sur un préfixe
/// NALU invalide tardif.
pub fn read_packet_message_with_scratch(
    r: &mut impl Read,
    scratch: &mut Vec<u8>,
    remaining_items: usize,
    remaining_bytes: usize,
    nal_length_size: Option<usize>,
) -> Result<Option<PacketMessage>, PacketError> {
    read_packet_message_inner(r, Some(scratch), || (remaining_items, remaining_bytes), nal_length_size)
}

/// Comme [`read_packet_message_with_scratch`], mais interroge le budget de file `(remaining_items,
/// remaining_bytes)` au moment où l'en-tête de la trame arrive sur le flux (avant toute lecture ou
/// allocation de la charge), afin de refléter les crédits libérés pendant l'attente sur le tube.
pub fn read_packet_message_with_scratch_budget(
    r: &mut impl Read,
    scratch: &mut Vec<u8>,
    budget: impl FnOnce() -> (usize, usize),
    nal_length_size: Option<usize>,
) -> Result<Option<PacketMessage>, PacketError> {
    read_packet_message_inner(r, Some(scratch), budget, nal_length_size)
}

fn read_packet_message_inner(
    r: &mut impl Read,
    scratch: Option<&mut Vec<u8>>,
    budget: impl FnOnce() -> (usize, usize),
    nal_length_size: Option<usize>,
) -> Result<Option<PacketMessage>, PacketError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            // EOF de transport en cours de lecture d'en-tête (pair fermé / tué), distinct d'une trame invalide.
            Ok(0) => return Err(PacketError::Io(io::ErrorKind::UnexpectedEof)),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(PacketError::EmptyFrame);
    }
    if len > MAX_VIDEO_PACKET_FRAME_LEN {
        return Err(PacketError::FrameTooLarge { len, max: MAX_VIDEO_PACKET_FRAME_LEN });
    }
    let (remaining_items, remaining_bytes) = budget();
    if remaining_items == 0 {
        return Err(PacketError::QueueLimitExceeded {
            queued_packets: MAX_PACKET_QUEUE_ITEMS.saturating_add(1),
            queued_bytes: MAX_PACKET_QUEUE_BYTES,
        });
    }
    let mut tag = [0u8; 1];
    read_exact(r, &mut tag)?;
    let kind = PacketKind::from_wire(tag[0]).ok_or(PacketError::UnknownTag(tag[0]))?;
    let max_len = kind.max_frame_len();
    if len > max_len {
        return Err(PacketError::FrameTooLarge { len, max: max_len });
    }
    match kind {
        PacketKind::StreamInit => read_stream_init_direct(r, len, remaining_bytes).map(Some),
        PacketKind::VideoPacket => {
            read_video_packet_direct(r, scratch, len, remaining_bytes, nal_length_size).map(Some)
        }
        PacketKind::Hello | PacketKind::Eos | PacketKind::Cancel | PacketKind::Credit | PacketKind::Error => {
            let mut buf = [0u8; MAX_PACKET_CONTROL_FRAME_LEN];
            buf[0] = tag[0];
            read_exact(r, &mut buf[1..len])?;
            decode_packet_frame(&buf[..len]).map(Some)
        }
    }
}

fn read_stream_init_direct(
    r: &mut impl Read,
    frame_len: usize,
    remaining_bytes: usize,
) -> Result<PacketMessage, PacketError> {
    let min_len = 1 + STREAM_INIT_HEADER_LEN + 1;
    if frame_len < min_len {
        return Err(PacketError::Truncated);
    }
    let expected_priv_len = frame_len - 1 - STREAM_INIT_HEADER_LEN;
    if expected_priv_len > MAX_CODEC_PRIVATE_LEN {
        return Err(PacketError::FrameTooLarge { len: frame_len, max: MAX_STREAM_INIT_FRAME_LEN });
    }
    if expected_priv_len > remaining_bytes {
        return Err(PacketError::QueueLimitExceeded {
            queued_packets: MAX_PACKET_QUEUE_ITEMS,
            queued_bytes: MAX_PACKET_QUEUE_BYTES.saturating_add(expected_priv_len),
        });
    }
    let mut hdr = [0u8; STREAM_INIT_HEADER_LEN];
    read_exact(r, &mut hdr)?;
    let mut c = Cursor(&hdr);
    let epoch = c.u32()?;
    let codec = Codec::from_wire(c.u8()?).ok_or(PacketError::InvalidField("codec"))?;
    let width = c.u32()?;
    let height = c.u32()?;
    let matrix = ColorMatrix::from_wire(c.u8()?).ok_or(PacketError::InvalidField("matrix"))?;
    let full_range = match c.u8()? {
        0 => false,
        1 => true,
        _ => return Err(PacketError::InvalidField("full_range")),
    };
    let sar = match (c.u16()?, c.u16()?) {
        (0, 0) => None,
        (num, den) => Some(Sar::new(num, den).ok_or(PacketError::InvalidField("sar"))?),
    };
    let rotation = Rotation::from_wire(c.u8()?).ok_or(PacketError::InvalidField("rotation"))?;
    let priv_len = c.u32()? as usize;
    if priv_len != expected_priv_len {
        return Err(if priv_len > expected_priv_len {
            PacketError::Truncated
        } else {
            PacketError::TrailingBytes(PacketKind::StreamInit)
        });
    }
    if !matches!(codec, Codec::H264 | Codec::Hevc | Codec::Mpeg4Part2) {
        return Err(PacketError::InvalidField("codec"));
    }
    if width == 0 || width > MAX_DIMENSION {
        return Err(PacketError::InvalidField("width"));
    }
    if height == 0 || height > MAX_DIMENSION {
        return Err(PacketError::InvalidField("height"));
    }
    if let Some(s) = sar
        && !s.is_valid()
    {
        return Err(PacketError::InvalidField("sar"));
    }
    let mut codec_private = vec![0u8; priv_len];
    read_exact(r, &mut codec_private)?;
    let msg = PacketMessage::StreamInit(StreamInit {
        epoch,
        codec,
        width,
        height,
        matrix,
        full_range,
        sar,
        rotation,
        codec_private,
    });
    msg.validate()?;
    Ok(msg)
}

fn read_video_packet_direct(
    r: &mut impl Read,
    scratch: Option<&mut Vec<u8>>,
    frame_len: usize,
    remaining_bytes: usize,
    nal_length_size: Option<usize>,
) -> Result<PacketMessage, PacketError> {
    let min_len = 1 + VIDEO_PACKET_HEADER_LEN + 1;
    if frame_len < min_len {
        return Err(PacketError::Truncated);
    }
    let expected_data_len = frame_len - 1 - VIDEO_PACKET_HEADER_LEN;
    if expected_data_len > MAX_VIDEO_PACKET_LEN {
        return Err(PacketError::FrameTooLarge { len: frame_len, max: MAX_VIDEO_PACKET_FRAME_LEN });
    }
    if expected_data_len > remaining_bytes {
        return Err(PacketError::QueueLimitExceeded {
            queued_packets: MAX_PACKET_QUEUE_ITEMS,
            queued_bytes: MAX_PACKET_QUEUE_BYTES.saturating_add(expected_data_len),
        });
    }
    let mut hdr = [0u8; VIDEO_PACKET_HEADER_LEN];
    read_exact(r, &mut hdr)?;
    let mut c = Cursor(&hdr);
    let epoch = c.u32()?;
    let pts_us = c.i64()?;
    let raw_dts = c.i64()?;
    let flags = c.u8()?;
    if flags & !VALID_FLAGS_MASK != 0 {
        return Err(PacketError::InvalidField("flags"));
    }
    let has_dts = flags & FLAG_HAS_DTS != 0;
    if !has_dts && raw_dts != 0 {
        return Err(PacketError::InvalidField("dts_us"));
    }
    let data_len = c.u32()? as usize;
    if data_len != expected_data_len {
        return Err(if data_len > expected_data_len {
            PacketError::Truncated
        } else {
            PacketError::TrailingBytes(PacketKind::VideoPacket)
        });
    }
    if !(-MAX_POSITION_US..=MAX_POSITION_US).contains(&pts_us) {
        return Err(PacketError::InvalidField("pts_us"));
    }
    if has_dts && !(-MAX_POSITION_US..=MAX_POSITION_US).contains(&raw_dts) {
        return Err(PacketError::InvalidField("dts_us"));
    }

    let data = match nal_length_size {
        Some(0) => {
            // Flux élémentaire brut (MPEG-4 Part 2) : `data_len` a déjà été vérifié contre
            // `MAX_VIDEO_PACKET_LEN` et `remaining_bytes` avant allocation.
            let mut buf = vec![0u8; data_len];
            read_exact(r, &mut buf)?;
            buf
        }
        Some(n) => read_validated_nalu_payload(r, scratch, data_len, n)?,
        None if scratch.is_some() => {
            // Sur le canal de paquets avec tampon réutilisable, un `VideoPacket` ne peut jamais
            // être reçu sans taille de préfixe NALU connue (ex. avant `StreamInit` ou après `Cancel`) :
            // refus immédiat avant toute allocation de la charge vidéo.
            return Err(PacketError::OutOfSequence {
                message: PacketKind::VideoPacket,
                state: PacketState::AwaitStreamInit,
            });
        }
        None => {
            let mut buf = vec![0u8; data_len];
            read_exact(r, &mut buf)?;
            buf
        }
    };
    let msg = PacketMessage::VideoPacket(VideoPacket {
        epoch,
        pts_us,
        dts_us: has_dts.then_some(raw_dts),
        is_keyframe: flags & FLAG_KEYFRAME != 0,
        discontinuity: flags & FLAG_DISCONTINUITY != 0,
        data,
    });
    msg.validate()?;
    Ok(msg)
}

/// Tampon pile utilisé pour valider toute la structure NALU des paquets <= 64 Kio avec zéro
/// allocation tas en cas de préfixe NALU invalide (même en dernière position).
const STACK_NALU_VALIDATION_BUF: usize = 64 * 1024;

/// Valide toute la structure NALU (tailles et préfixes) d'un paquet length-prefixed avant toute
/// allocation par NALU. Les paquets jusqu'à 64 Kio sont validés entièrement sur la pile (zéro
/// allocation tas sur rejet) ; au-delà, un tampon `scratch` réutilisable évite toute allocation
/// jusqu'à validation complète de tous les NALU.
fn read_validated_nalu_payload(
    r: &mut impl Read,
    scratch: Option<&mut Vec<u8>>,
    data_len: usize,
    nal_length_size: usize,
) -> Result<Vec<u8>, PacketError> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(PacketError::InvalidNalu);
    }

    let mut stack_buf = [0u8; STACK_NALU_VALIDATION_BUF];
    let mut stack_written = 0usize;
    let mut spilled: Option<Vec<u8>> = None;
    let mut using_scratch = false;
    let mut scratch = scratch;

    if let Some(buf) = scratch.as_deref_mut() {
        buf.clear();
        if data_len > STACK_NALU_VALIDATION_BUF {
            if data_len > buf.capacity() {
                return Err(PacketError::FrameTooLarge {
                    len: data_len,
                    max: buf.capacity().max(STACK_NALU_VALIDATION_BUF),
                });
            }
            using_scratch = true;
        }
    }

    let mut remaining = data_len;
    let mut non_empty_nalus = 0usize;
    let mut prefix = [0u8; 4];

    while remaining > 0 {
        if remaining < nal_length_size {
            return Err(PacketError::InvalidNalu);
        }
        read_exact(r, &mut prefix[..nal_length_size])?;
        remaining -= nal_length_size;
        let nal_len = match nal_length_size {
            1 => usize::from(prefix[0]),
            2 => usize::from(u16::from_be_bytes([prefix[0], prefix[1]])),
            4 => u32::from_be_bytes(prefix) as usize,
            _ => return Err(PacketError::InvalidNalu),
        };
        if nal_len > remaining {
            return Err(PacketError::InvalidNalu);
        }
        let chunk_len = nal_length_size + nal_len;
        if nal_len > 0 {
            non_empty_nalus += 1;
        }

        if using_scratch {
            let buf = scratch.as_deref_mut().expect("scratch présent");
            let start = buf.len();
            buf.extend_from_slice(&prefix[..nal_length_size]);
            if nal_len > 0 {
                buf.resize(start + chunk_len, 0);
                read_exact(r, &mut buf[start + nal_length_size..start + chunk_len])?;
                remaining -= nal_len;
            }
        } else if spilled.is_none() && stack_written + chunk_len <= STACK_NALU_VALIDATION_BUF {
            stack_buf[stack_written..stack_written + nal_length_size].copy_from_slice(&prefix[..nal_length_size]);
            stack_written += nal_length_size;
            if nal_len > 0 {
                read_exact(r, &mut stack_buf[stack_written..stack_written + nal_len])?;
                stack_written += nal_len;
                remaining -= nal_len;
            }
        } else {
            let out = spilled.get_or_insert_with(|| {
                let mut v = Vec::with_capacity(data_len);
                v.extend_from_slice(&stack_buf[..stack_written]);
                v
            });
            out.extend_from_slice(&prefix[..nal_length_size]);
            if nal_len > 0 {
                let start = out.len();
                out.resize(start + nal_len, 0);
                read_exact(r, &mut out[start..start + nal_len])?;
                remaining -= nal_len;
            }
        }
    }

    if non_empty_nalus == 0 {
        return Err(PacketError::InvalidNalu);
    }

    if using_scratch {
        let buf = scratch.as_deref().expect("scratch présent");
        Ok(buf.to_vec())
    } else if let Some(out) = spilled {
        Ok(out)
    } else {
        Ok(stack_buf[..stack_written].to_vec())
    }
}

/// File bornée côté consommateur (au plus 64 paquets et 32 Mio).
#[derive(Debug, Default)]
pub struct PacketQueue {
    items: VecDeque<VideoPacket>,
    bytes: usize,
}

impl PacketQueue {
    pub fn new() -> PacketQueue {
        PacketQueue::default()
    }

    pub fn queued_packets(&self) -> usize {
        self.items.len()
    }

    pub fn queued_bytes(&self) -> usize {
        self.bytes
    }

    pub fn remaining_packets(&self) -> usize {
        MAX_PACKET_QUEUE_ITEMS.saturating_sub(self.items.len())
    }

    pub fn remaining_bytes(&self) -> usize {
        MAX_PACKET_QUEUE_BYTES.saturating_sub(self.bytes)
    }

    pub fn push(&mut self, pkt: VideoPacket) -> Result<(), PacketError> {
        PacketMessage::VideoPacket(pkt.clone()).validate()?;
        let next_items = self.items.len().saturating_add(1);
        let next_bytes = self.bytes.saturating_add(pkt.data.len());
        if next_items > MAX_PACKET_QUEUE_ITEMS || next_bytes > MAX_PACKET_QUEUE_BYTES {
            return Err(PacketError::QueueLimitExceeded { queued_packets: next_items, queued_bytes: next_bytes });
        }
        self.bytes = next_bytes;
        self.items.push_back(pkt);
        Ok(())
    }

    pub fn pop(&mut self) -> Option<VideoPacket> {
        let pkt = self.items.pop_front()?;
        self.bytes = self.bytes.saturating_sub(pkt.data.len());
        Some(pkt)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }
}

/// Automate de validation de session sur le canal de paquets v1 côté `utsushi-decode`.
#[derive(Debug)]
pub struct PacketSession {
    state: PacketState,
    epoch: Option<u32>,
}

impl Default for PacketSession {
    fn default() -> PacketSession {
        PacketSession::new()
    }
}

impl PacketSession {
    pub fn new() -> PacketSession {
        PacketSession { state: PacketState::AwaitHello, epoch: None }
    }

    pub fn state(&self) -> PacketState {
        self.state
    }

    pub fn epoch(&self) -> Option<u32> {
        self.epoch
    }

    pub fn close(&mut self) {
        self.state = PacketState::Closed;
    }

    /// Valide un message entrant émis par `utsushi-analyze` vers `utsushi-decode`.
    /// Toute violation ferme définitivement la session.
    pub fn receive(&mut self, msg: &PacketMessage) -> Result<(), PacketError> {
        if self.state == PacketState::Closed {
            return Err(PacketError::Closed);
        }
        if let Err(err) = msg.validate() {
            self.state = PacketState::Closed;
            return Err(err);
        }
        let res = self.step_receive(msg);
        if res.is_err() {
            self.state = PacketState::Closed;
        }
        res
    }

    fn step_receive(&mut self, msg: &PacketMessage) -> Result<(), PacketError> {
        match msg {
            PacketMessage::Credit { .. } => Err(PacketError::WrongDirection(PacketKind::Credit)),
            PacketMessage::Error { .. } => {
                self.state = PacketState::Closed;
                Ok(())
            }
            PacketMessage::Cancel { .. } => {
                self.state = PacketState::Closed;
                Ok(())
            }
            PacketMessage::Hello { role } => {
                if self.state != PacketState::AwaitHello {
                    return Err(PacketError::OutOfSequence { message: PacketKind::Hello, state: self.state });
                }
                if *role != Role::Analyze {
                    return Err(PacketError::RoleMismatch);
                }
                self.state = PacketState::AwaitStreamInit;
                Ok(())
            }
            PacketMessage::StreamInit(init) => {
                if !matches!(
                    self.state,
                    PacketState::AwaitStreamInit | PacketState::Streaming | PacketState::EndOfStream
                ) {
                    return Err(PacketError::OutOfSequence { message: PacketKind::StreamInit, state: self.state });
                }
                if let Some(current) = self.epoch
                    && init.epoch <= current
                {
                    return Err(PacketError::EpochNotIncreasing { current, got: init.epoch });
                }
                self.epoch = Some(init.epoch);
                self.state = PacketState::Streaming;
                Ok(())
            }
            PacketMessage::VideoPacket(pkt) => {
                if self.state != PacketState::Streaming {
                    return Err(PacketError::OutOfSequence { message: PacketKind::VideoPacket, state: self.state });
                }
                let expected = self.epoch.unwrap_or(0);
                if pkt.epoch != expected {
                    return Err(PacketError::EpochMismatch { expected, got: pkt.epoch });
                }
                Ok(())
            }
            PacketMessage::Eos { epoch } => {
                if self.state != PacketState::Streaming {
                    return Err(PacketError::OutOfSequence { message: PacketKind::Eos, state: self.state });
                }
                let expected = self.epoch.unwrap_or(0);
                if *epoch != expected {
                    return Err(PacketError::EpochMismatch { expected, got: *epoch });
                }
                self.state = PacketState::EndOfStream;
                Ok(())
            }
        }
    }
}

struct ChannelInner {
    queue: VecDeque<PacketMessage>,
    queued_packets: usize,
    queued_bytes: usize,
    epoch: u32,
    cancelled: bool,
    senders: usize,
    receiver_alive: bool,
}

struct SharedChannel {
    state: Mutex<ChannelInner>,
    not_full: Condvar,
    not_empty: Condvar,
}

/// Producteur du canal borné avec contre-pression (<= 64 paquets et <= 32 Mio).
pub struct PacketSender {
    shared: Arc<SharedChannel>,
}

/// Consommateur du canal borné avec gestion d'époque et annulation propre.
pub struct PacketReceiver {
    shared: Arc<SharedChannel>,
}

/// Crée un canal de paquets borné (64 paquets / 32 Mio) avec contre-pression et annulation propre.
pub fn packet_channel(initial_epoch: u32) -> (PacketSender, PacketReceiver) {
    let shared = Arc::new(SharedChannel {
        state: Mutex::new(ChannelInner {
            queue: VecDeque::new(),
            queued_packets: 0,
            queued_bytes: 0,
            epoch: initial_epoch,
            cancelled: false,
            senders: 1,
            receiver_alive: true,
        }),
        not_full: Condvar::new(),
        not_empty: Condvar::new(),
    });
    (PacketSender { shared: Arc::clone(&shared) }, PacketReceiver { shared })
}

impl Clone for PacketSender {
    fn clone(&self) -> PacketSender {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.senders = guard.senders.saturating_add(1);
        }
        PacketSender { shared: Arc::clone(&self.shared) }
    }
}

impl Drop for PacketSender {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.senders = guard.senders.saturating_sub(1);
            if guard.senders == 0 {
                self.shared.not_empty.notify_all();
            }
        }
    }
}

impl Drop for PacketReceiver {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.receiver_alive = false;
            guard.queue.clear();
            guard.queued_packets = 0;
            guard.queued_bytes = 0;
            self.shared.not_full.notify_all();
        }
    }
}

impl PacketSender {
    /// Envoie un message en appliquant la contre-pression sur tous les types de trames
    /// (file bornée à 64 trames et 32 Mio).
    pub fn send(&self, msg: PacketMessage) -> Result<(), PacketError> {
        msg.validate()?;
        let bytes = msg.queued_bytes();
        let mut guard = self.shared.state.lock().map_err(|_| PacketError::Closed)?;
        loop {
            if guard.cancelled {
                return Err(PacketError::Cancelled);
            }
            if !guard.receiver_alive {
                return Err(PacketError::Closed);
            }
            let fits_items = guard.queued_packets < MAX_PACKET_QUEUE_ITEMS;
            let fits_bytes = guard.queued_bytes.saturating_add(bytes) <= MAX_PACKET_QUEUE_BYTES;
            if fits_items && fits_bytes {
                guard.queued_packets += 1;
                guard.queued_bytes += bytes;
                guard.queue.push_back(msg);
                self.shared.not_empty.notify_one();
                return Ok(());
            }
            guard = self.shared.not_full.wait(guard).map_err(|_| PacketError::Closed)?;
        }
    }

    pub fn current_epoch(&self) -> u32 {
        self.shared.state.lock().map(|g| g.epoch).unwrap_or(0)
    }
}

impl PacketReceiver {
    /// Reçoit le message suivant ; `Ok(None)` si le canal est annulé ou si tous les producteurs ont fermé.
    pub fn recv(&self) -> Result<Option<PacketMessage>, PacketError> {
        let mut guard = self.shared.state.lock().map_err(|_| PacketError::Closed)?;
        loop {
            if guard.cancelled {
                return Ok(None);
            }
            if let Some(msg) = guard.queue.pop_front() {
                guard.queued_packets = guard.queued_packets.saturating_sub(1);
                guard.queued_bytes = guard.queued_bytes.saturating_sub(msg.queued_bytes());
                self.shared.not_full.notify_one();
                return Ok(Some(msg));
            }
            if guard.senders == 0 {
                return Ok(None);
            }
            guard = self.shared.not_empty.wait(guard).map_err(|_| PacketError::Closed)?;
        }
    }

    /// Change d'époque, purge les messages en attente de l'époque précédente et réveille les producteurs.
    pub fn advance_epoch(&self, new_epoch: u32) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.epoch = new_epoch;
            guard.queue.clear();
            guard.queued_packets = 0;
            guard.queued_bytes = 0;
            self.shared.not_full.notify_all();
        }
    }

    /// Annule et ferme proprement le canal : purge la file et réveille producteurs et consommateur.
    pub fn cancel(&self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.cancelled = true;
            guard.queue.clear();
            guard.queued_packets = 0;
            guard.queued_bytes = 0;
            self.shared.not_full.notify_all();
            self.shared.not_empty.notify_all();
        }
    }

    pub fn queued_packets(&self) -> usize {
        self.shared.state.lock().map(|g| g.queued_packets).unwrap_or(0)
    }

    pub fn queued_bytes(&self) -> usize {
        self.shared.state.lock().map(|g| g.queued_bytes).unwrap_or(0)
    }
}

fn read_exact(r: &mut impl Read, buf: &mut [u8]) -> Result<(), PacketError> {
    // Préserve `UnexpectedEof` comme erreur de transport (pair fermé au milieu d'une trame),
    // sans la confondre avec `PacketError::Truncated` (trame reçue en entier mais incohérente).
    r.read_exact(buf).map_err(io_error)
}

fn io_error(e: io::Error) -> PacketError {
    PacketError::Io(e.kind())
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn remaining(&self) -> usize {
        self.0.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], PacketError> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(PacketError::Truncated)?;
        self.0 = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, PacketError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, PacketError> {
        let bytes: [u8; 2] = self.take(2)?.try_into().map_err(|_| PacketError::Truncated)?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, PacketError> {
        let bytes: [u8; 4] = self.take(4)?.try_into().map_err(|_| PacketError::Truncated)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn i64(&mut self) -> Result<i64, PacketError> {
        let bytes: [u8; 8] = self.take(8)?.try_into().map_err(|_| PacketError::Truncated)?;
        Ok(i64::from_le_bytes(bytes))
    }
}
