//! Encodage et décodage à la main. Trame : `[longueur u32][étiquette u8][charge]`, la longueur compte
//! l'étiquette et la charge. Entiers petit-boutiens. Chaque message a une charge de forme fixe, sauf
//! `PoolInit` (poignées et nom, dont les nombres sont bornés avant toute lecture).

use std::io::{self, Read, Write};

use crate::PROTOCOL_VERSION;
use crate::error::IpcError;
use crate::limits::*;
use crate::message::{Codec, ColorMatrix, ErrorCode, Kind, Message, PoolInit, ProbeInfo, Role};

/// Marqueur de la poignée de main : écarte un flux qui n'est pas du protocole.
const MAGIC: [u8; 4] = *b"UTSU";

impl Kind {
    fn from_tag(tag: u8) -> Result<Kind, IpcError> {
        Kind::from_wire(tag).ok_or(IpcError::UnknownTag(tag))
    }
}

/// Valide `msg` puis ajoute sa trame complète (préfixe de longueur compris) à `out`.
/// En cas d'erreur, `out` est laissé tel qu'il était.
pub fn encode_frame(msg: &Message, out: &mut Vec<u8>) -> Result<(), IpcError> {
    msg.validate()?;
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    out.push(msg.kind().to_wire());
    match msg {
        Message::Hello { role } => {
            out.extend_from_slice(&MAGIC);
            out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
            out.push(role.to_wire());
        }
        Message::Open { epoch, file_handle, start_us } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&file_handle.to_le_bytes());
            out.extend_from_slice(&start_us.to_le_bytes());
        }
        Message::Probe(p) => {
            out.extend_from_slice(&p.duration_ms.to_le_bytes());
            out.extend_from_slice(&p.width.to_le_bytes());
            out.extend_from_slice(&p.height.to_le_bytes());
            out.extend_from_slice(&[p.codec.to_wire(), p.tracks]);
        }
        Message::PoolInit(p) => {
            out.extend_from_slice(&p.epoch.to_le_bytes());
            out.extend_from_slice(&p.luid.to_le_bytes());
            out.extend_from_slice(&p.width.to_le_bytes());
            out.extend_from_slice(&p.height.to_le_bytes());
            out.extend_from_slice(&[p.matrix.to_wire(), p.full_range as u8, p.handles.len() as u8]);
            for handle in &p.handles {
                out.extend_from_slice(&handle.to_le_bytes());
            }
            out.extend_from_slice(&p.fence.to_le_bytes());
            out.push(p.decoder.len() as u8);
            out.extend_from_slice(p.decoder.as_bytes());
        }
        Message::FrameReady { epoch, slot, fence_val, pts_us } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&slot.to_le_bytes());
            out.extend_from_slice(&fence_val.to_le_bytes());
            out.extend_from_slice(&pts_us.to_le_bytes());
        }
        Message::FrameRelease { epoch, slot, fence_val } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&slot.to_le_bytes());
            out.extend_from_slice(&fence_val.to_le_bytes());
        }
        Message::Eos { epoch } => out.extend_from_slice(&epoch.to_le_bytes()),
        Message::Error { code } => out.push(code.to_wire()),
    }
    let len = out.len() - start - 4;
    debug_assert!(len <= MAX_FRAME_LEN, "les bornes de validate() garantissent la taille");
    out[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(())
}

/// Décode une trame privée de son préfixe de longueur (étiquette et charge). Les bornes sont vérifiées
/// avant toute lecture ou allocation qui en dépend ; tout ce qui est accepté a passé [`Message::validate`].
pub fn decode_frame(frame: &[u8]) -> Result<Message, IpcError> {
    if frame.is_empty() {
        return Err(IpcError::EmptyFrame);
    }
    if frame.len() > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge(frame.len()));
    }
    let kind = Kind::from_tag(frame[0])?;
    let mut r = Cursor(&frame[1..]);
    let msg = match kind {
        Kind::Hello => {
            if r.take(4)? != MAGIC {
                return Err(IpcError::BadMagic);
            }
            let version = r.u16()?;
            if version != PROTOCOL_VERSION {
                return Err(IpcError::UnsupportedVersion(version));
            }
            Message::Hello { role: Role::from_wire(r.u8()?).ok_or(IpcError::InvalidField("role"))? }
        }
        Kind::Open => Message::Open { epoch: r.u32()?, file_handle: r.u64()?, start_us: r.i64()? },
        Kind::Probe => Message::Probe(ProbeInfo {
            duration_ms: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
            codec: Codec::from_wire(r.u8()?).ok_or(IpcError::InvalidField("codec"))?,
            tracks: r.u8()?,
        }),
        Kind::PoolInit => Message::PoolInit(decode_pool(&mut r)?),
        Kind::FrameReady => {
            Message::FrameReady { epoch: r.u32()?, slot: r.u32()?, fence_val: r.u64()?, pts_us: r.i64()? }
        }
        Kind::FrameRelease => Message::FrameRelease { epoch: r.u32()?, slot: r.u32()?, fence_val: r.u64()? },
        Kind::Eos => Message::Eos { epoch: r.u32()? },
        Kind::Error => Message::Error { code: ErrorCode::from_wire(r.u8()?).ok_or(IpcError::InvalidField("code"))? },
    };
    r.finish(kind)?;
    msg.validate()?;
    Ok(msg)
}

fn decode_pool(r: &mut Cursor) -> Result<PoolInit, IpcError> {
    let epoch = r.u32()?;
    let luid = r.u64()?;
    let width = r.u32()?;
    let height = r.u32()?;
    let matrix = ColorMatrix::from_wire(r.u8()?).ok_or(IpcError::InvalidField("matrix"))?;
    let full_range = match r.u8()? {
        0 => false,
        1 => true,
        _ => return Err(IpcError::InvalidField("full_range")),
    };
    let count = r.u8()? as usize;
    if !(1..=MAX_POOL_SLOTS).contains(&count) {
        return Err(IpcError::InvalidField("handles"));
    }
    let handles = (0..count).map(|_| r.u64()).collect::<Result<Vec<_>, _>>()?;
    let fence = r.u64()?;
    let name_len = r.u8()? as usize;
    if name_len > MAX_DECODER_NAME {
        return Err(IpcError::InvalidField("decoder"));
    }
    let decoder = String::from_utf8(r.take(name_len)?.to_vec()).map_err(|_| IpcError::InvalidField("decoder"))?;
    Ok(PoolInit { epoch, luid, width, height, matrix, full_range, handles, fence, decoder })
}

/// Écrit la trame d'un message ; retourne le nombre d'octets écrits (préfixe compris).
pub fn write_message(w: &mut impl Write, msg: &Message) -> Result<usize, IpcError> {
    let mut frame = Vec::with_capacity(MAX_FRAME_LEN + 4);
    encode_frame(msg, &mut frame)?;
    w.write_all(&frame).map_err(io_error)?;
    w.flush().map_err(io_error)?;
    Ok(frame.len())
}

/// Lit un message. `Ok(None)` en fin de flux propre (aucun octet de la trame suivante).
/// La longueur annoncée est contrôlée avant de lire la charge, qui tient dans un tampon fixe.
pub fn read_message(r: &mut impl Read) -> Result<Option<Message>, IpcError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match r.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(IpcError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge(len));
    }
    let mut buf = [0u8; MAX_FRAME_LEN];
    r.read_exact(&mut buf[..len])
        .map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { IpcError::Truncated } else { io_error(e) })?;
    decode_frame(&buf[..len]).map(Some)
}

fn io_error(e: io::Error) -> IpcError {
    IpcError::Io(e.kind())
}

/// Lecture séquentielle d'une charge ; jamais de panique ni de lecture hors du tampon.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], IpcError> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(IpcError::Truncated)?;
        self.0 = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], IpcError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, IpcError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, IpcError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, IpcError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, IpcError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, IpcError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn finish(self, kind: Kind) -> Result<(), IpcError> {
        if self.0.is_empty() { Ok(()) } else { Err(IpcError::TrailingBytes(kind)) }
    }
}
