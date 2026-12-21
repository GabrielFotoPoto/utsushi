//! Démultiplexeur AVI borné, H.264 seul (sous-lot M.5 de `docs/LOT-MACOS.md`, 0 `unsafe`).
//!
//! macOS n'a pas de lecteur AVI système utilisable par descripteur : les paquets viennent d'ici, comme pour MOV et MKV.
//! - **Index** : celui du fichier (OpenDML ou `idx1`) s'il désigne bien toutes les images, sinon le parcours des données.
//! - **Flux** : converti d'Annex B vers des unités préfixées par leur longueur, le format du canal de paquets.
//! - **Heure d'affichage** : AVI n'en stocke pas. Elle est déduite de l'ordre des images du flux ([`DisplayOrder`]).

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

mod container;
mod nal;
mod order;

use std::io::{Read, Seek, SeekFrom};

use utsushi_ipc::limits::MAX_POSITION_US;
use utsushi_ipc::{Codec, ColorMatrix, Rotation};

use self::container::{Sample, Source};
use self::nal::{NalFormat, first_sps, length_prefixed, parameters};
use self::order::DisplayOrder;
use super::{DemuxError, DemuxPacket, VideoTrackConfig};

type Result<T> = std::result::Result<T, DemuxError>;

/// Un bloc plus court et sans unité est une image répétée, pas une image abîmée.
const FILLER_BYTES: usize = 8;
/// Blocs illisibles sautés à la suite : au-delà, c'est le fichier qui l'est.
const MAX_UNREADABLE: u32 = 1000;
/// Images qui peuvent suivre une image clé et s'afficher avant elle (H.264 A.3.1 : 16 images de référence).
const MAX_LEADING: usize = 16;

/// Démultiplexeur AVI de la première piste vidéo, si elle est en H.264.
pub struct AviDemuxer<R> {
    source: Source<R>,
    config: VideoTrackConfig,
    samples: Vec<Sample>,
    /// `scale` et `rate` de la piste.
    timing: (u32, u32),
    format: NalFormat,
    order: DisplayOrder,
    cursor: usize,
    discontinuity: bool,
}

impl<R: Read + Seek> AviDemuxer<R> {
    pub fn open(mut reader: R) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        let mut source = Source { reader, len, chunks: 0 };
        let mut layout = source.layout()?;
        let mut stream = layout.video.take().ok_or(DemuxError::NoVideoTrack)?;

        let first = source.first_image(&layout.data, stream.number)?.ok_or(DemuxError::MalformedData)?;
        let (codec_private, format) = parameters(std::mem::take(&mut stream.extra), &first)?;
        let samples = source.samples(&layout, &stream, format)?;
        let mut demuxer = AviDemuxer {
            order: DisplayOrder::new(first_sps(&codec_private)),
            config: VideoTrackConfig {
                codec: Codec::H264,
                width: stream.width,
                height: stream.height,
                duration_us: 0,
                matrix: ColorMatrix::Unknown,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private,
            },
            source,
            samples,
            timing: (stream.scale, stream.rate),
            format,
            cursor: 0,
            discontinuity: false,
        };
        let duration = demuxer.time_us(i64::try_from(demuxer.samples.len()).unwrap_or(i64::MAX))?;
        demuxer.config.duration_us = u64::try_from(duration).unwrap_or(0);
        Ok(demuxer)
    }

    pub fn video_config(&self) -> &VideoTrackConfig {
        &self.config
    }

    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>> {
        let mut unreadable = 0u32;
        loop {
            let Some(sample) = self.samples.get(self.cursor).copied() else { return Ok(None) };
            let frame = i64::try_from(self.cursor).unwrap_or(i64::MAX);
            self.cursor = self.cursor.saturating_add(1);
            if sample.size == 0 {
                self.order.repeat();
                continue;
            }
            let raw = self.source.sample(sample)?;
            let nals = self.format.nals(&raw);
            if nals.is_empty() {
                if raw.len() <= FILLER_BYTES {
                    self.order.repeat();
                }
                unreadable = unreadable.saturating_add(1);
                if unreadable > MAX_UNREADABLE {
                    return Err(DemuxError::MalformedData);
                }
                continue;
            }
            let leading = if self.order.needs_start() { self.leading_images(&nals) } else { 0 };
            let rank = self.order.rank(frame, &nals, leading);
            let pts_us = self.time_us(rank)?;
            let data = match self.format {
                NalFormat::AnnexB => length_prefixed(&nals)?,
                NalFormat::Prefixed(_) => raw,
            };
            let discontinuity = std::mem::take(&mut self.discontinuity);
            let is_keyframe = sample.keyframe;
            return Ok(Some(DemuxPacket { pts_us, dts_us: None, is_keyframe, discontinuity, data }));
        }
    }

    /// Groupe ouvert : les images B qui suivent l'image clé `nals` dans le fichier et s'affichent avant elle.
    fn leading_images(&mut self, nals: &[&[u8]]) -> i64 {
        let Some((first, false)) = self.order.position(nals) else { return 0 };
        let next: Vec<Sample> = self.samples.iter().skip(self.cursor).take(MAX_LEADING).copied().collect();
        let mut leading = 0i64;
        for sample in next.into_iter().filter(|sample| sample.size > 0) {
            let Ok(head) = self.source.head(sample) else { break };
            match self.order.position(&self.format.nals(&head)) {
                Some((lsb, false)) if self.order.is_before(lsb, first) => leading = leading.saturating_add(1),
                _ => break,
            }
        }
        leading
    }

    /// Se place sur la dernière image clé au plus tard à `target_us`, ou sur la première image clé.
    pub fn seek(&mut self, target_us: i64) -> Result<()> {
        let (scale, rate) = self.timing;
        let target = i128::from(target_us.max(0))
            .checked_mul(i128::from(rate))
            .and_then(|ticks| ticks.checked_div(i128::from(scale).checked_mul(1_000_000)?))
            .and_then(|frame| usize::try_from(frame).ok())
            .unwrap_or(usize::MAX);
        let is_key = |sample: &Sample| sample.keyframe && sample.size > 0;
        let before = self.samples.iter().take(target.saturating_add(1)).rposition(is_key);
        self.cursor = before.or_else(|| self.samples.iter().position(is_key)).unwrap_or(0);
        self.discontinuity = true;
        self.order.restart();
        Ok(())
    }

    fn time_us(&self, frame: i64) -> Result<i64> {
        let (scale, rate) = self.timing;
        i128::from(frame)
            .checked_mul(i128::from(scale))
            .and_then(|ticks| ticks.checked_mul(1_000_000)?.checked_div(i128::from(rate)))
            .and_then(|us| i64::try_from(us).ok())
            .filter(|us| us.unsigned_abs() <= MAX_POSITION_US.unsigned_abs())
            .ok_or(DemuxError::InvalidTimestamp)
    }
}
