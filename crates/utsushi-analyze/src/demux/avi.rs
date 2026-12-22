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
use utsushi_ipc::mpeg4::{VolInfo, VopHeader, find_and_parse_vol, parse_vop_header, validate_packet_vols};
use utsushi_ipc::{Codec, ColorMatrix, Rotation};

use self::container::{Sample, Source, map_vol_error, map_vol_reject};
use self::nal::{NalFormat, annexb_nals, avcc_from, first_sps, is_avcc, length_prefixed, with_avcc};
use self::order::DisplayOrder;
use super::{DemuxError, DemuxPacket, VideoTrackConfig};

type Result<T> = std::result::Result<T, DemuxError>;

/// Un bloc plus court et sans unité est une image répétée, pas une image abîmée.
const FILLER_BYTES: usize = 8;
/// Blocs illisibles sautés à la suite : au-delà, c'est le fichier qui l'est.
const MAX_UNREADABLE: u32 = 1000;
/// Nombre maximal de chunks inspectes a la suite pour trouver une vraie image cle VOP I (ouverture / seek).
const MAX_KEYFRAME_SCAN: usize = 1000;
/// Reserve du budget `MAX_KEYFRAME_SCAN` conservee pour la phase 2 du seek (verification des cles marquees).
const PHASE2_KEYFRAME_RESERVE: usize = 100;
/// Images qui peuvent suivre une image clé et s'afficher avant elle (H.264 A.3.1 : 16 images de référence).
const MAX_LEADING: usize = 16;
/// Images observées à l'ouverture : assez pour voir une image B si le flux en a.
const OBSERVED: usize = 32;

enum CodecState {
    H264 { format: NalFormat, order: DisplayOrder },
    Mpeg4Part2 { vol: VolInfo },
}

/// Démultiplexeur AVI de la première piste vidéo (H.264 M.5a ou MPEG-4 Part 2 F.6b.2).
pub struct AviDemuxer<R> {
    source: Source<R>,
    config: VideoTrackConfig,
    samples: Vec<Sample>,
    /// `scale` et `rate` de la piste.
    timing: (u32, u32),
    state: CodecState,
    cursor: usize,
    discontinuity: bool,
}

impl<R: Read + Seek> AviDemuxer<R> {
    pub fn open(mut reader: R) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        let mut source = Source { reader, len, chunks: 0 };
        let mut layout = source.layout()?;
        let mut stream = layout.video.take().ok_or(DemuxError::NoVideoTrack)?;

        match stream.codec {
            Codec::H264 => {
                let first = source.first_image(&layout.data, stream.number)?.ok_or(DemuxError::MalformedData)?;
                let extra = std::mem::take(&mut stream.extra);
                let (codec_private, format) = if is_avcc(&extra) {
                    with_avcc(extra, &first)?
                } else {
                    let sets = source.parameter_sets(&layout.data, stream.number, extra)?;
                    (avcc_from(&annexb_nals(&sets))?, NalFormat::AnnexB)
                };
                let samples = source.samples(&layout, &stream, format)?;
                let duration =
                    frame_pts_us(i64::try_from(samples.len()).unwrap_or(i64::MAX), stream.scale, stream.rate)?;
                let mut demuxer = AviDemuxer {
                    state: CodecState::H264 { format, order: DisplayOrder::new(first_sps(&codec_private)) },
                    config: VideoTrackConfig {
                        codec: Codec::H264,
                        width: stream.width,
                        height: stream.height,
                        duration_us: u64::try_from(duration).unwrap_or(0),
                        matrix: ColorMatrix::Unknown,
                        full_range: false,
                        sar: None,
                        rotation: Rotation::Deg0,
                        codec_private,
                    },
                    source,
                    samples,
                    timing: (stream.scale, stream.rate),
                    cursor: 0,
                    discontinuity: false,
                };
                // Rien ne se décode avant la première image clé.
                demuxer.cursor = demuxer.first_keyframe();
                demuxer.observe_order();
                Ok(demuxer)
            }
            Codec::Mpeg4Part2 => {
                let (mut samples, _) = source.mpeg4_samples(&layout, &stream)?;
                let codec_private = source.find_mpeg4_vol_bytes(&samples, &stream.extra)?;
                if codec_private.is_empty() {
                    return Err(DemuxError::MalformedData);
                }
                let vol = find_and_parse_vol(&codec_private).map_err(map_vol_error)?;
                vol.validate_supported().map_err(map_vol_reject)?;
                if vol.width != stream.width || vol.height != stream.height {
                    return Err(DemuxError::MalformedData);
                }
                // Verification bornee a l'ouverture : controle chaque chunk jusqu'a la 1re vraie image cle (VOP I),
                // y compris les chunks de taille 0 (en-tete RIFF reel verifie) et les `idx1` sans drapeau `AVIIF_KEYFRAME`.
                let mut first_key: Option<usize> = None;
                let mut scanned = 0usize;
                for (idx, sample) in samples.iter_mut().enumerate() {
                    if scanned >= MAX_KEYFRAME_SCAN {
                        break;
                    }
                    scanned = scanned.saturating_add(1);
                    let head = source.head_for_vop(*sample)?;
                    if sample.size == 0 {
                        sample.keyframe = false;
                        sample.keyframe_verified = true;
                        continue;
                    }
                    let is_vop_i = parse_vop_header(&vol, &head).is_some_and(VopHeader::is_keyframe);
                    sample.keyframe = is_vop_i;
                    sample.keyframe_verified = true;
                    if is_vop_i {
                        first_key = Some(idx);
                        break;
                    }
                }
                let first_key = first_key.ok_or(DemuxError::MalformedData)?;
                let duration =
                    frame_pts_us(i64::try_from(samples.len()).unwrap_or(i64::MAX), stream.scale, stream.rate)?;
                Ok(AviDemuxer {
                    state: CodecState::Mpeg4Part2 { vol },
                    config: VideoTrackConfig {
                        codec: Codec::Mpeg4Part2,
                        width: stream.width,
                        height: stream.height,
                        duration_us: u64::try_from(duration).unwrap_or(0),
                        matrix: ColorMatrix::Unknown,
                        full_range: false,
                        sar: None,
                        rotation: Rotation::Deg0,
                        codec_private,
                    },
                    source,
                    samples,
                    timing: (stream.scale, stream.rate),
                    cursor: first_key,
                    discontinuity: false,
                })
            }
            _ => Err(DemuxError::UnsupportedCodec),
        }
    }

    /// Lit l'en-tête des premières images pour savoir comment leur ordre est compté.
    fn observe_order(&mut self) {
        let first: Vec<Sample> = self.samples.iter().skip(self.cursor).take(OBSERVED).copied().collect();
        for sample in first.into_iter().filter(|sample| sample.size > 0) {
            // Une image illisible sera refusée ou sautée à sa lecture.
            let Ok(head) = self.source.head(sample) else { break };
            let CodecState::H264 { format, order } = &mut self.state else { return };
            order.observe(&format.nals(&head));
        }
        if let CodecState::H264 { order, .. } = &mut self.state {
            order.restart();
        }
    }

    pub fn video_config(&self) -> &VideoTrackConfig {
        &self.config
    }

    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>> {
        match &self.state {
            CodecState::H264 { .. } => self.next_h264_packet(),
            CodecState::Mpeg4Part2 { .. } => self.next_mpeg4_packet(),
        }
    }

    fn next_mpeg4_packet(&mut self) -> Result<Option<DemuxPacket>> {
        let (scale, rate) = self.timing;
        loop {
            let idx = self.cursor;
            let Some(sample) = self.samples.get(idx).copied() else { return Ok(None) };
            let frame = i64::try_from(idx).unwrap_or(i64::MAX);
            self.cursor = self.cursor.saturating_add(1);
            // Un chunk `00dc` vide avance l'indice temporel sans emettre de paquet,
            // mais son en-tete RIFF reel (8 o) reste verifie (`CorruptMedia` en cas d'ecart).
            if sample.size == 0 {
                let _ = self.source.head_for_vop(sample)?;
                continue;
            }
            // Lit l'en-tete RIFF reel (8 o) + donnees ensemble ; ecart -> CorruptMedia exact, sans repli.
            let raw = self.source.verified_sample(sample)?;
            let is_keyframe = if let CodecState::Mpeg4Part2 { vol, .. } = &self.state {
                validate_packet_vols(vol, &raw).map_err(map_vol_error)?;
                if sample.keyframe_verified {
                    sample.keyframe
                } else {
                    let verified = parse_vop_header(vol, &raw).is_some_and(VopHeader::is_keyframe);
                    if let Some(slot) = self.samples.get_mut(idx) {
                        slot.keyframe = verified;
                        slot.keyframe_verified = true;
                    }
                    verified
                }
            } else {
                false
            };
            let pts_us = frame_pts_us(frame, scale, rate)?;
            let discontinuity = std::mem::take(&mut self.discontinuity);
            return Ok(Some(DemuxPacket { pts_us, dts_us: None, is_keyframe, discontinuity, data: raw }));
        }
    }

    fn next_h264_packet(&mut self) -> Result<Option<DemuxPacket>> {
        let mut unreadable = 0u32;
        loop {
            let Some(sample) = self.samples.get(self.cursor).copied() else { return Ok(None) };
            let frame = i64::try_from(self.cursor).unwrap_or(i64::MAX);
            self.cursor = self.cursor.saturating_add(1);
            let CodecState::H264 { format, order } = &mut self.state else {
                return Err(DemuxError::UnsupportedCodec);
            };
            if sample.size == 0 {
                order.repeat();
                continue;
            }
            let format = *format;
            let raw = self.source.sample(sample)?;
            let nals = format.nals(&raw);
            if nals.is_empty() {
                if raw.len() <= FILLER_BYTES {
                    order.repeat();
                    continue;
                }
                unreadable = unreadable.saturating_add(1);
                if unreadable > MAX_UNREADABLE {
                    return Err(DemuxError::MalformedData);
                }
                continue;
            }
            order.adopt(&nals);
            let needs_start = order.needs_start();
            let leading = if needs_start { self.leading_images(&nals, self.cursor) } else { 0 };
            let CodecState::H264 { order, .. } = &mut self.state else {
                return Err(DemuxError::UnsupportedCodec);
            };
            let rank = order.rank(frame, &nals, leading);
            let pts_us = frame_pts_us(rank, self.timing.0, self.timing.1)?;
            // Reconstruit même s'il était déjà préfixé : une image abîmée donne ainsi un paquet valide.
            let data = length_prefixed(&nals, format.length_size())?;
            let discontinuity = std::mem::take(&mut self.discontinuity);
            let is_keyframe = sample.keyframe;
            return Ok(Some(DemuxPacket { pts_us, dts_us: None, is_keyframe, discontinuity, data }));
        }
    }

    /// Groupe ouvert : nombre d'images B qui suivent l'image clé `nals` dans le fichier, à partir de `next`, et s'affichent
    /// avant elle.
    fn leading_images(&mut self, nals: &[&[u8]], next: usize) -> i64 {
        let CodecState::H264 { format, order } = &self.state else { return 0 };
        let Some((first, false)) = order.position(nals) else { return 0 };
        let format = *format;
        let next: Vec<Sample> = self.samples.iter().skip(next).take(MAX_LEADING).copied().collect();
        let mut leading = 0i64;
        for sample in next {
            let Ok(head) = self.source.head(sample) else { break };
            let nals = format.nals(&head);
            if nals.is_empty() {
                continue;
            }
            let CodecState::H264 { order, .. } = &self.state else { break };
            match order.position(&nals) {
                Some((lsb, false)) if order.is_before(lsb, first) => leading = leading.saturating_add(1),
                _ => break,
            }
        }
        leading
    }

    fn first_keyframe(&self) -> usize {
        self.samples.iter().position(Sample::is_entry_point).unwrap_or(0)
    }

    fn verify_mpeg4_keyframe(&mut self, idx: usize, sample: Sample) -> Result<bool> {
        let head = self.source.head_for_vop(sample)?;
        let is_vop_i = if let CodecState::Mpeg4Part2 { vol } = &self.state {
            parse_vop_header(vol, &head).is_some_and(VopHeader::is_keyframe)
        } else {
            false
        };
        if let Some(slot) = self.samples.get_mut(idx) {
            slot.keyframe = is_vop_i;
            slot.keyframe_verified = true;
        }
        Ok(is_vop_i)
    }

    /// Se place sur la dernière image clé affichée au plus tard à `target_us`, ou sur la première image clé.
    pub fn seek(&mut self, target_us: i64) -> Result<()> {
        let (scale, rate) = self.timing;
        let mut end = frame_index_upper_bound(self.samples.len(), target_us, scale, rate);

        if let CodecState::Mpeg4Part2 { .. } = self.state {
            let first_key = self.first_keyframe();
            let search_end = end.min(self.samples.len());
            let mut found = first_key;
            if search_end > first_key {
                // Cle marquee la plus proche en arriere dans `first_key..search_end`.
                let nearest_marked = self
                    .samples
                    .get(first_key..search_end)
                    .and_then(|slice| slice.iter().rposition(Sample::is_entry_point))
                    .map_or(first_key, |rel| first_key.saturating_add(rel));

                // 1. Depuis la cible, cherche en arriere une vraie image I dans la limite de `MAX_KEYFRAME_SCAN`,
                // sans depasser la cle marquee la plus proche et en gardant une reserve pour la phase 2
                // s'il existe une cle marquee a verifier au-dela de `first_key`.
                let phase1_limit = if nearest_marked > first_key {
                    MAX_KEYFRAME_SCAN.saturating_sub(PHASE2_KEYFRAME_RESERVE)
                } else {
                    MAX_KEYFRAME_SCAN
                };
                let mut scanned = 0usize;
                let mut hit_real = false;
                let mut idx = search_end;
                while idx > nearest_marked {
                    idx = idx.saturating_sub(1);
                    let Some(sample) = self.samples.get(idx).copied() else {
                        break;
                    };
                    if sample.size == 0 {
                        continue;
                    }
                    if sample.keyframe_verified {
                        if sample.keyframe {
                            found = idx;
                            hit_real = true;
                            break;
                        }
                        continue;
                    }
                    if scanned >= phase1_limit {
                        break;
                    }
                    scanned = scanned.saturating_add(1);
                    if self.verify_mpeg4_keyframe(idx, sample)? {
                        found = idx;
                        hit_real = true;
                        break;
                    }
                }

                // 2. A defaut, utiliser la cle marquee la plus proche (en verifiant qu'il s'agit bien d'un vrai VOP I ;
                // si faux drapeau, remonter aux cles marquees precedentes dans le meme budget partage `MAX_KEYFRAME_SCAN`).
                if !hit_real {
                    let mut m_end = nearest_marked.saturating_add(1).min(search_end);
                    while m_end > first_key {
                        let Some(rel) = self
                            .samples
                            .get(first_key..m_end)
                            .and_then(|slice| slice.iter().rposition(Sample::is_entry_point))
                        else {
                            break;
                        };
                        let m_idx = first_key.saturating_add(rel);
                        m_end = m_idx;
                        let Some(sample) = self.samples.get(m_idx).copied() else {
                            break;
                        };
                        if sample.keyframe_verified {
                            if sample.keyframe {
                                found = m_idx;
                                break;
                            }
                            continue;
                        }
                        if scanned >= MAX_KEYFRAME_SCAN {
                            break;
                        }
                        scanned = scanned.saturating_add(1);
                        if self.verify_mpeg4_keyframe(m_idx, sample)? {
                            found = m_idx;
                            break;
                        }
                    }
                }
            }
            self.cursor = found;
            self.discontinuity = true;
            return Ok(());
        }

        let target = if end == self.samples.len()
            && frame_pts_us(i64::try_from(self.samples.len()).unwrap_or(i64::MAX), scale, rate)
                .is_ok_and(|pts| pts <= target_us)
        {
            usize::MAX
        } else {
            end.saturating_sub(1)
        };

        self.cursor = loop {
            let before = self.samples.iter().take(end).rposition(Sample::is_entry_point);
            let Some((key, sample)) = before.and_then(|key| Some((key, *self.samples.get(key)?))) else {
                break self.first_keyframe();
            };
            let head = self.source.head(sample)?;
            let CodecState::H264 { format, order } = &mut self.state else {
                break self.first_keyframe();
            };
            order.restart();
            let nals = format.nals(&head);
            order.adopt(&nals);
            let leading = usize::try_from(self.leading_images(&nals, key.saturating_add(1))).unwrap_or(0);
            if key.saturating_add(leading) <= target {
                break key;
            }
            end = key;
        };
        self.discontinuity = true;
        if let CodecState::H264 { order, .. } = &mut self.state {
            order.restart();
        }
        Ok(())
    }
}

/// Renvoie le nombre d'indices dans `0..len` dont `frame_pts_us(idx, scale, rate) <= target_us`
/// (borne superieure exclusive par recherche binaire, evitant les erreurs d'arrondi a 23,976 / 29,97 i/s).
fn frame_index_upper_bound(len: usize, target_us: i64, scale: u32, rate: u32) -> usize {
    if target_us < 0 || len == 0 {
        return 0;
    }
    let mut lo = 0usize;
    let mut hi = len;
    while lo < hi {
        let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
        let le = i64::try_from(mid)
            .ok()
            .and_then(|idx| frame_pts_us(idx, scale, rate).ok())
            .is_some_and(|pts| pts <= target_us);
        if le {
            lo = mid.saturating_add(1);
        } else {
            hi = mid;
        }
    }
    lo
}

/// Calcule `pts_us = floor(index * dwScale * 1_000_000 / dwRate)` en arithmetique verifiee.
fn frame_pts_us(index: i64, scale: u32, rate: u32) -> Result<i64> {
    if scale == 0 || rate == 0 {
        return Err(DemuxError::InvalidTimestamp);
    }
    i128::from(index)
        .checked_mul(i128::from(scale))
        .and_then(|ticks| ticks.checked_mul(1_000_000)?.checked_div(i128::from(rate)))
        .and_then(|us| i64::try_from(us).ok())
        .filter(|us| us.unsigned_abs() <= MAX_POSITION_US.unsigned_abs())
        .ok_or(DemuxError::InvalidTimestamp)
}
