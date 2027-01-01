//! Encodage et décodage à la main. Trame : `[longueur u32][étiquette u8][charge]`, la longueur compte
//! l'étiquette et la charge. Entiers petit-boutiens. Chaque message a une charge de forme fixe, sauf
//! `PoolInit` et `Probe` (poignées, nom, pistes et chapitres, dont les nombres et les longueurs sont bornés avant
//! toute lecture). Seule la sonde peut dépasser `MAX_CONTROL_FRAME_LEN`.

use std::io::{self, Read, Write};

use crate::PROTOCOL_VERSION;
use crate::error::IpcError;
use crate::limits::*;
use crate::message::{
    AudioRingInit, ChapterInfo, Codec, ColorMatrix, Container, ErrorCode, Kind, Message, PixelFormat, PoolInit,
    ProbeInfo, Role, Rotation, Sar, SeekMode, SubtitleCue, SubtitleImageHeader, SubtitleLine, SubtitleSpan, Title,
    TrackInfo, TrackKind, VideoInfo,
};

/// Marqueur de la poignée de main : écarte un flux qui n'est pas du protocole.
const MAGIC: [u8; 4] = *b"UTSU";

impl Kind {
    fn from_tag(tag: u8) -> Result<Kind, IpcError> {
        Kind::from_wire(tag).ok_or(IpcError::UnknownTag(tag))
    }

    /// Taille maximale de la trame de ce message (étiquette et charge).
    fn max_frame_len(self) -> usize {
        if matches!(self, Kind::Probe | Kind::SubtitleCues | Kind::SubtitleImageData) {
            MAX_FRAME_LEN
        } else {
            MAX_CONTROL_FRAME_LEN
        }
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
        Message::Probe(p) => encode_probe(p, out),
        Message::PoolInit(p) => {
            out.extend_from_slice(&p.epoch.to_le_bytes());
            out.extend_from_slice(&p.luid.to_le_bytes());
            out.extend_from_slice(&p.width.to_le_bytes());
            out.extend_from_slice(&p.height.to_le_bytes());
            out.extend_from_slice(&[p.matrix.to_wire(), p.full_range as u8, p.pixel_format.to_wire()]);
            encode_sar(p.sar, out);
            out.push(p.rotation.to_wire());
            out.push(p.handles.len() as u8);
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
        Message::Seek { epoch, mode, target_us } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.push(mode.to_wire());
            out.extend_from_slice(&target_us.to_le_bytes());
        }
        Message::Step { epoch } | Message::Stats { epoch } => out.extend_from_slice(&epoch.to_le_bytes()),
        Message::Rate { epoch, rate_permille } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&rate_permille.to_le_bytes());
        }
        Message::StatsReply { epoch, video_bitrate_bps, audio_bitrate_bps } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&video_bitrate_bps.to_le_bytes());
            out.extend_from_slice(&audio_bitrate_bps.to_le_bytes());
        }
        Message::AudioRingInit(r) => {
            out.extend_from_slice(&r.epoch.to_le_bytes());
            out.extend_from_slice(&r.handle.to_le_bytes());
            out.extend_from_slice(&r.capacity_bytes.to_le_bytes());
            out.extend_from_slice(&r.sample_rate.to_le_bytes());
            out.push(r.channels);
            out.push(r.decoder.len() as u8);
            out.extend_from_slice(r.decoder.as_bytes());
        }
        Message::SelectAudioTrack { epoch, track_id } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&track_id.to_le_bytes());
        }
        Message::OpenAudio { epoch, file_handle, start_us, track_id } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&file_handle.to_le_bytes());
            out.extend_from_slice(&start_us.to_le_bytes());
            out.extend_from_slice(&track_id.to_le_bytes());
        }
        Message::AudioTrackReply { epoch, track_id, code, sample_rate, channels } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&track_id.to_le_bytes());
            out.push(code.map_or(0, ErrorCode::to_wire));
            out.extend_from_slice(&sample_rate.to_le_bytes());
            out.push(*channels);
        }
        Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&offset_bytes.to_le_bytes());
            out.extend_from_slice(&frames.to_le_bytes());
            out.extend_from_slice(&pts_us.to_le_bytes());
        }
        Message::AudioBlockRelease { epoch, offset_bytes, frames } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&offset_bytes.to_le_bytes());
            out.extend_from_slice(&frames.to_le_bytes());
        }
        Message::SubtitleCues { last, cues } => encode_cues(*last, cues, out),
        Message::SubtitleNextTrack { track_id } => out.extend_from_slice(&track_id.to_le_bytes()),
        Message::SubtitleTracksDone => {}
        Message::OpenSubtitles { epoch, file_handle, aux_handle, track_id, format_hint } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&file_handle.to_le_bytes());
            out.extend_from_slice(&aux_handle.to_le_bytes());
            out.extend_from_slice(&track_id.to_le_bytes());
            out.push(format_hint.to_wire());
        }
        Message::SubtitleWindow { epoch, from_ms, to_ms } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&from_ms.to_le_bytes());
            out.extend_from_slice(&to_ms.to_le_bytes());
        }
        Message::SubtitleImage(h) => {
            out.extend_from_slice(&h.epoch.to_le_bytes());
            out.extend_from_slice(&h.start_ms.to_le_bytes());
            out.extend_from_slice(&h.end_ms.to_le_bytes());
            for v in [h.x, h.y, h.width, h.height, h.canvas_width, h.canvas_height, h.palette_len] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&h.data_len.to_le_bytes());
        }
        Message::SubtitleImageData { epoch, index, bytes } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&index.to_le_bytes());
            out.extend_from_slice(bytes);
        }
        Message::SubtitleWindowDone { epoch, from_ms } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&from_ms.to_le_bytes());
        }
        Message::MeasureAudio { epoch, file_handle, track_id } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&file_handle.to_le_bytes());
            out.extend_from_slice(&track_id.to_le_bytes());
        }
        Message::AudioLoudness { epoch, integrated_lufs, true_peak_dbtp } => {
            out.extend_from_slice(&epoch.to_le_bytes());
            out.extend_from_slice(&integrated_lufs.to_le_bytes());
            out.extend_from_slice(&true_peak_dbtp.to_le_bytes());
        }
    }
    let len = out.len() - start - 4;
    // Les bornes de `validate()` garantissent la taille, sauf pour un lot de cues : sa taille dépend du texte.
    if len > msg.kind().max_frame_len() {
        out.truncate(start);
        return Err(IpcError::FrameTooLarge(len));
    }
    out[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(())
}

fn encode_cues(last: bool, cues: &[SubtitleCue], out: &mut Vec<u8>) {
    out.push(last as u8);
    out.extend_from_slice(&(cues.len() as u16).to_le_bytes());
    for cue in cues {
        out.extend_from_slice(&cue.start_ms.to_le_bytes());
        out.extend_from_slice(&cue.end_ms.to_le_bytes());
        out.push(cue.alignment | u8::from(cue.truncated) << 4);
        out.push(cue.lines.len() as u8);
        for line in &cue.lines {
            out.push(line.spans.len() as u8);
            for span in &line.spans {
                out.push(
                    u8::from(span.bold)
                        | u8::from(span.italic) << 1
                        | u8::from(span.underline) << 2
                        | u8::from(span.color.is_some()) << 3,
                );
                if let Some(color) = span.color {
                    out.extend_from_slice(&color.to_le_bytes()[..3]);
                }
                out.extend_from_slice(&(span.text.len() as u16).to_le_bytes());
                out.extend_from_slice(span.text.as_bytes());
            }
        }
    }
}

fn encode_probe(p: &ProbeInfo, out: &mut Vec<u8>) {
    out.push(p.container.to_wire());
    out.extend_from_slice(&p.duration_ms.to_le_bytes());
    match &p.video {
        None => out.push(0),
        Some(video) => {
            out.push(1);
            out.extend_from_slice(&video.width.to_le_bytes());
            out.extend_from_slice(&video.height.to_le_bytes());
            out.extend_from_slice(&[video.codec.to_wire(), video.pixel_format.to_wire()]);
            encode_sar(video.sar, out);
            out.push(video.rotation.to_wire());
        }
    }
    out.push(p.tracks.len() as u8);
    for track in &p.tracks {
        out.push(track.kind.to_wire());
        out.extend_from_slice(&track.language.unwrap_or([0; 3]));
        encode_title(&track.title, out);
        out.push(track.codec.to_wire());
        out.push(track.channels);
        out.extend_from_slice(&track.sample_rate.to_le_bytes());
        out.push(track.default as u8);
        out.extend_from_slice(&track.track_id.to_le_bytes());
        out.push(track.forced as u8);
        out.push(track.hearing_impaired as u8);
    }
    out.push(p.chapters.len() as u8);
    for chapter in &p.chapters {
        out.extend_from_slice(&chapter.start_ms.to_le_bytes());
        encode_title(&chapter.title, out);
    }
}

/// 0:0 veut dire « inconnu » ; `validate` a déjà écarté tout SAR nul.
fn encode_sar(sar: Option<Sar>, out: &mut Vec<u8>) {
    let (num, den) = sar.map_or((0, 0), |sar| (sar.num, sar.den));
    out.extend_from_slice(&num.to_le_bytes());
    out.extend_from_slice(&den.to_le_bytes());
}

fn encode_title(title: &Title, out: &mut Vec<u8>) {
    out.push(title.as_str().len() as u8);
    out.extend_from_slice(title.as_str().as_bytes());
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
    if frame.len() > kind.max_frame_len() {
        return Err(IpcError::FrameTooLarge(frame.len()));
    }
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
        Kind::Probe => Message::Probe(decode_probe(&mut r)?),
        Kind::PoolInit => Message::PoolInit(decode_pool(&mut r)?),
        Kind::FrameReady => {
            Message::FrameReady { epoch: r.u32()?, slot: r.u32()?, fence_val: r.u64()?, pts_us: r.i64()? }
        }
        Kind::FrameRelease => Message::FrameRelease { epoch: r.u32()?, slot: r.u32()?, fence_val: r.u64()? },
        Kind::Eos => Message::Eos { epoch: r.u32()? },
        Kind::Error => Message::Error { code: ErrorCode::from_wire(r.u8()?).ok_or(IpcError::InvalidField("code"))? },
        Kind::Seek => Message::Seek {
            epoch: r.u32()?,
            mode: SeekMode::from_wire(r.u8()?).ok_or(IpcError::InvalidField("mode"))?,
            target_us: r.i64()?,
        },
        Kind::Step => Message::Step { epoch: r.u32()? },
        Kind::Rate => Message::Rate { epoch: r.u32()?, rate_permille: r.u16()? },
        Kind::Stats => Message::Stats { epoch: r.u32()? },
        Kind::StatsReply => {
            Message::StatsReply { epoch: r.u32()?, video_bitrate_bps: r.u32()?, audio_bitrate_bps: r.u32()? }
        }
        Kind::AudioRingInit => Message::AudioRingInit(decode_audio_ring(&mut r)?),
        Kind::SelectAudioTrack => Message::SelectAudioTrack { epoch: r.u32()?, track_id: r.u32()? },
        Kind::OpenAudio => {
            Message::OpenAudio { epoch: r.u32()?, file_handle: r.u64()?, start_us: r.i64()?, track_id: r.u32()? }
        }
        Kind::AudioTrackReply => Message::AudioTrackReply {
            epoch: r.u32()?,
            track_id: r.u32()?,
            code: match r.u8()? {
                0 => None,
                raw => Some(ErrorCode::from_wire(raw).ok_or(IpcError::InvalidField("code"))?),
            },
            sample_rate: r.u32()?,
            channels: r.u8()?,
        },
        Kind::AudioBlockReady => {
            Message::AudioBlockReady { epoch: r.u32()?, offset_bytes: r.u32()?, frames: r.u32()?, pts_us: r.i64()? }
        }
        Kind::AudioBlockRelease => {
            Message::AudioBlockRelease { epoch: r.u32()?, offset_bytes: r.u32()?, frames: r.u32()? }
        }
        Kind::SubtitleCues => decode_cues(&mut r)?,
        Kind::SubtitleNextTrack => Message::SubtitleNextTrack { track_id: r.u32()? },
        Kind::SubtitleTracksDone => Message::SubtitleTracksDone,
        Kind::OpenSubtitles => Message::OpenSubtitles {
            epoch: r.u32()?,
            file_handle: r.u64()?,
            aux_handle: r.u64()?,
            track_id: r.u32()?,
            format_hint: Codec::from_wire(r.u8()?).ok_or(IpcError::InvalidField("codec"))?,
        },
        Kind::SubtitleWindow => Message::SubtitleWindow { epoch: r.u32()?, from_ms: r.i64()?, to_ms: r.i64()? },
        Kind::SubtitleImage => Message::SubtitleImage(SubtitleImageHeader {
            epoch: r.u32()?,
            start_ms: r.i64()?,
            end_ms: r.i64()?,
            x: r.u16()?,
            y: r.u16()?,
            width: r.u16()?,
            height: r.u16()?,
            canvas_width: r.u16()?,
            canvas_height: r.u16()?,
            palette_len: r.u16()?,
            data_len: r.u32()?,
        }),
        Kind::SubtitleImageData => {
            let (epoch, index) = (r.u32()?, r.u16()?);
            let rest = r.remaining();
            if rest == 0 || rest > MAX_IMAGE_CHUNK {
                return Err(IpcError::InvalidField("image_chunk"));
            }
            Message::SubtitleImageData { epoch, index, bytes: r.take(rest)?.to_vec() }
        }
        Kind::SubtitleWindowDone => Message::SubtitleWindowDone { epoch: r.u32()?, from_ms: r.i64()? },
        Kind::MeasureAudio => Message::MeasureAudio { epoch: r.u32()?, file_handle: r.u64()?, track_id: r.u32()? },
        Kind::AudioLoudness => {
            Message::AudioLoudness { epoch: r.u32()?, integrated_lufs: r.f32()?, true_peak_dbtp: r.f32()? }
        }
    };
    r.finish(kind)?;
    msg.validate()?;
    Ok(msg)
}

fn decode_probe(r: &mut Cursor) -> Result<ProbeInfo, IpcError> {
    let container = Container::from_wire(r.u8()?).ok_or(IpcError::InvalidField("container"))?;
    let duration_ms = r.u64()?;
    let video = match r.u8()? {
        0 => None,
        1 => Some(VideoInfo {
            width: r.u32()?,
            height: r.u32()?,
            codec: Codec::from_wire(r.u8()?).ok_or(IpcError::InvalidField("codec"))?,
            pixel_format: PixelFormat::from_wire(r.u8()?).ok_or(IpcError::InvalidField("pixel_format"))?,
            sar: decode_sar(r)?,
            rotation: Rotation::from_wire(r.u8()?).ok_or(IpcError::InvalidField("rotation"))?,
        }),
        _ => return Err(IpcError::InvalidField("video")),
    };
    // Les nombres sont bornés avant toute réservation ou lecture qui en dépend.
    let track_count = usize::from(r.u8()?);
    if track_count > usize::from(MAX_TRACKS) {
        return Err(IpcError::InvalidField("tracks"));
    }
    let mut tracks = Vec::with_capacity(track_count);
    for _ in 0..track_count {
        let kind = TrackKind::from_wire(r.u8()?).ok_or(IpcError::InvalidField("track_kind"))?;
        let language = match r.array::<3>()? {
            [0, 0, 0] => None,
            code => Some(code),
        };
        let title = decode_title(r)?;
        let codec = Codec::from_wire(r.u8()?).ok_or(IpcError::InvalidField("codec"))?;
        let channels = r.u8()?;
        let sample_rate = r.u32()?;
        let default = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(IpcError::InvalidField("default")),
        };
        let track_id = r.u32()?;
        let forced = decode_flag(r, "forced")?;
        let hearing_impaired = decode_flag(r, "hearing_impaired")?;
        tracks.push(TrackInfo {
            kind,
            language,
            title,
            codec,
            channels,
            sample_rate,
            default,
            track_id,
            forced,
            hearing_impaired,
        });
    }
    let chapter_count = usize::from(r.u8()?);
    if chapter_count > MAX_CHAPTERS {
        return Err(IpcError::InvalidField("chapters"));
    }
    let mut chapters = Vec::with_capacity(chapter_count);
    for _ in 0..chapter_count {
        chapters.push(ChapterInfo { start_ms: r.u64()?, title: decode_title(r)? });
    }
    Ok(ProbeInfo { container, duration_ms, video, tracks, chapters })
}

/// Un octet 0 ou 1 ; toute autre valeur est refusée (la sonde du fils ramène un drapeau douteux à `false` avant l'envoi).
fn decode_flag(r: &mut Cursor, field: &'static str) -> Result<bool, IpcError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(IpcError::InvalidField(field)),
    }
}

/// Les nombres (cues, lignes, fragments, octets) sont bornés avant toute réservation ou lecture qui en dépend ; le
/// texte doit être de l'UTF-8. Son contenu n'est pas jugé ici : le principal le revalide.
fn decode_cues(r: &mut Cursor) -> Result<Message, IpcError> {
    let last = decode_flag(r, "last")?;
    let count = usize::from(r.u16()?);
    if count > MAX_CUES_PER_FRAME {
        return Err(IpcError::InvalidField("cues"));
    }
    let mut cues = Vec::with_capacity(count);
    for _ in 0..count {
        let (start_ms, end_ms) = (r.i64()?, r.i64()?);
        let flags = r.u8()?;
        let (alignment, truncated) = (flags & 0x0F, flags & 0x10 != 0);
        if alignment > 9 || flags & 0xE0 != 0 {
            return Err(IpcError::InvalidField("cue_alignment"));
        }
        let line_count = usize::from(r.u8()?);
        if line_count > MAX_CUE_LINES {
            return Err(IpcError::InvalidField("cue_lines"));
        }
        let (mut spans_total, mut bytes_total) = (0usize, 0usize);
        let mut lines = Vec::with_capacity(line_count);
        for _ in 0..line_count {
            let span_count = usize::from(r.u8()?);
            spans_total += span_count;
            if spans_total > MAX_CUE_SPANS {
                return Err(IpcError::InvalidField("cue_spans"));
            }
            let mut spans = Vec::with_capacity(span_count);
            for _ in 0..span_count {
                let style = r.u8()?;
                if style & !0b1111 != 0 {
                    return Err(IpcError::InvalidField("style"));
                }
                let color = if style & 8 != 0 {
                    let rgb = r.take(3)?;
                    Some(u32::from_le_bytes([rgb[0], rgb[1], rgb[2], 0]))
                } else {
                    None
                };
                let len = usize::from(r.u16()?);
                bytes_total += len;
                if len == 0 || bytes_total > MAX_CUE_TEXT_BYTES {
                    return Err(IpcError::InvalidField("cue_text"));
                }
                let text = std::str::from_utf8(r.take(len)?).map_err(|_| IpcError::InvalidField("cue_text"))?;
                spans.push(SubtitleSpan {
                    text: text.to_string(),
                    bold: style & 1 != 0,
                    italic: style & 2 != 0,
                    underline: style & 4 != 0,
                    color,
                });
            }
            lines.push(SubtitleLine { spans });
        }
        cues.push(SubtitleCue { start_ms, end_ms, alignment, truncated, lines });
    }
    Ok(Message::SubtitleCues { last, cues })
}

fn decode_sar(r: &mut Cursor) -> Result<Option<Sar>, IpcError> {
    match (r.u16()?, r.u16()?) {
        (0, 0) => Ok(None),
        (num, den) => Sar::new(num, den).map(Some).ok_or(IpcError::InvalidField("sar")),
    }
}

/// Longueur bornée avant de lire le texte ; UTF-8 et caractères interdits refusés par [`Title::new`].
fn decode_title(r: &mut Cursor) -> Result<Title, IpcError> {
    let len = usize::from(r.u8()?);
    if len > MAX_TITLE_LEN {
        return Err(IpcError::InvalidField("title"));
    }
    let text = std::str::from_utf8(r.take(len)?).map_err(|_| IpcError::InvalidField("title"))?;
    Title::new(text)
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
    let pixel_format = PixelFormat::from_wire(r.u8()?).ok_or(IpcError::InvalidField("pixel_format"))?;
    let sar = decode_sar(r)?;
    let rotation = Rotation::from_wire(r.u8()?).ok_or(IpcError::InvalidField("rotation"))?;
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
    Ok(PoolInit {
        epoch,
        luid,
        width,
        height,
        matrix,
        full_range,
        pixel_format,
        sar,
        rotation,
        handles,
        fence,
        decoder,
    })
}

fn decode_audio_ring(r: &mut Cursor) -> Result<AudioRingInit, IpcError> {
    let epoch = r.u32()?;
    let handle = r.u64()?;
    let capacity_bytes = r.u32()?;
    let sample_rate = r.u32()?;
    let channels = r.u8()?;
    let name_len = r.u8()? as usize;
    if name_len > MAX_DECODER_NAME {
        return Err(IpcError::InvalidField("decoder"));
    }
    let decoder = String::from_utf8(r.take(name_len)?.to_vec()).map_err(|_| IpcError::InvalidField("decoder"))?;
    Ok(AudioRingInit { epoch, handle, capacity_bytes, sample_rate, channels, decoder })
}

/// Écrit la trame d'un message ; retourne le nombre d'octets écrits (préfixe compris).
pub fn write_message(w: &mut impl Write, msg: &Message) -> Result<usize, IpcError> {
    // La capacité couvre tout message de contrôle ; la sonde, seule à pouvoir dépasser, fait grandir le tampon.
    let mut frame = Vec::with_capacity(MAX_CONTROL_FRAME_LEN + 4);
    encode_frame(msg, &mut frame)?;
    w.write_all(&frame).map_err(io_error)?;
    w.flush().map_err(io_error)?;
    Ok(frame.len())
}

/// Lit un message. `Ok(None)` en fin de flux propre (aucun octet de la trame suivante).
/// La longueur annoncée est contrôlée avant de lire la charge. Une trame de contrôle tient dans un tampon fixe ;
/// seule une sonde peut être plus longue, et son étiquette est vérifiée avant de réserver quoi que ce soit.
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
    // L'étiquette est lue seule avant la charge : une trame longue hors sonde est refusée immédiatement.
    let mut tag = [0u8; 1];
    read_exact(r, &mut tag)?;
    if len > MAX_CONTROL_FRAME_LEN {
        if Kind::from_tag(tag[0])?.max_frame_len() < len {
            return Err(IpcError::FrameTooLarge(len));
        }
        let mut frame = vec![0u8; len];
        frame[0] = tag[0];
        read_exact(r, &mut frame[1..])?;
        return decode_frame(&frame).map(Some);
    }
    let mut buf = [0u8; MAX_CONTROL_FRAME_LEN];
    buf[0] = tag[0];
    read_exact(r, &mut buf[1..len])?;
    decode_frame(&buf[..len]).map(Some)
}

fn read_exact(r: &mut impl Read, buf: &mut [u8]) -> Result<(), IpcError> {
    r.read_exact(buf)
        .map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { IpcError::Truncated } else { io_error(e) })
}

fn io_error(e: io::Error) -> IpcError {
    IpcError::Io(e.kind())
}

/// Lecture séquentielle d'une charge ; jamais de panique ni de lecture hors du tampon.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    /// Octets restants.
    fn remaining(&self) -> usize {
        self.0.len()
    }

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

    fn f32(&mut self) -> Result<f32, IpcError> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    fn finish(self, kind: Kind) -> Result<(), IpcError> {
        if self.0.is_empty() { Ok(()) } else { Err(IpcError::TrailingBytes(kind)) }
    }
}
