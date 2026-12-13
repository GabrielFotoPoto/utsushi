//! Demultiplexeur Matroska (MKV) minimal et borne pour le spike F.2.
//! Zero `unsafe`, zero panique, profondeur EBML <= 32, paquets <= 16 Mio, pieces jointes ignorees.

use std::io::{Read, Seek, SeekFrom};

use crate::annexb::{CodecConfig, MAX_PACKET_BYTES, parse_avcc, parse_hvcc};

pub const MAX_EBML_DEPTH: usize = 32;
pub const MAX_CODEC_PRIVATE_BYTES: usize = 64 * 1024;
pub const MAX_CUES_ENTRIES: usize = 100_000;
pub const MAX_CUES_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_ELEMENTS_SCANNED: usize = 500_000;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_ATTACHMENTS: u32 = 0x1941_A469;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CLUSTER_TIMESTAMP: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_REFERENCE_BLOCK: u32 = 0xFB;

#[derive(Debug, Clone)]
pub struct DemuxPacket {
    pub data: Vec<u8>,
    /// Horodatage de presentation en microsecondes.
    pub pts_us: i64,
    pub keyframe: bool,
}

#[derive(Debug, Clone)]
pub struct VideoTrackInfo {
    pub width: u32,
    pub height: u32,
    pub config: CodecConfig,
}

#[derive(Debug, Clone, Copy)]
struct CueEntry {
    pts_us: i64,
    cluster_file_pos: u64,
}

pub struct MkvDemuxer<R> {
    reader: R,
    file_len: u64,
    segment_data_start: u64,
    segment_end: u64,
    first_cluster_pos: u64,
    timestamp_scale_ns: u64,
    video_track_num: u64,
    pub track: VideoTrackInfo,
    cues: Vec<CueEntry>,
    pub skipped_attachments: usize,
    // Etat de lecture courante dans les Clusters.
    current_cluster_end: u64,
    current_cluster_ts: u64,
    elements_read: usize,
}

impl<R: Read + Seek> MkvDemuxer<R> {
    pub fn open(mut reader: R) -> Result<Self, String> {
        let file_len = reader.seek(SeekFrom::End(0)).map_err(|e| format!("seek fin: {e}"))?;
        reader.seek(SeekFrom::Start(0)).map_err(|e| format!("seek debut: {e}"))?;

        let (ebml_id, ebml_size) = read_element_header(&mut reader, file_len)?;
        if ebml_id != ID_EBML {
            return Err("signature EBML absente".into());
        }
        let ebml_end = checked_end(stream_pos(&mut reader)?, ebml_size, file_len)?;
        reader.seek(SeekFrom::Start(ebml_end)).map_err(|e| format!("skip EBML: {e}"))?;

        // Localise le Segment.
        let (seg_id, seg_size) = read_element_header(&mut reader, file_len)?;
        if seg_id != ID_SEGMENT {
            return Err("element Segment absent".into());
        }
        let segment_data_start = stream_pos(&mut reader)?;
        let segment_end = match seg_size {
            Some(s) => checked_end(segment_data_start, Some(s), file_len)?,
            None => file_len,
        };

        let mut timestamp_scale_ns = 1_000_000u64;
        let mut video_track: Option<(u64, VideoTrackInfo)> = None;
        let mut cues = Vec::new();
        let mut first_cluster_pos = None;
        let mut skipped_attachments = 0usize;
        let mut elements_read = 0usize;

        let mut pos = segment_data_start;
        while pos < segment_end {
            elements_read = elements_read.checked_add(1).ok_or("trop d'elements")?;
            if elements_read > MAX_ELEMENTS_SCANNED {
                return Err("limite MAX_ELEMENTS_SCANNED depassee".into());
            }
            reader.seek(SeekFrom::Start(pos)).map_err(|e| format!("seek seg: {e}"))?;
            let (id, size) = read_element_header(&mut reader, segment_end)?;
            let data_start = stream_pos(&mut reader)?;
            let elem_end = match size {
                Some(s) => checked_end(data_start, Some(s), segment_end)?,
                None => segment_end,
            };

            match id {
                ID_INFO => {
                    timestamp_scale_ns = parse_info(&mut reader, elem_end, 2)?;
                }
                ID_TRACKS => {
                    video_track = parse_tracks(&mut reader, elem_end, 2)?;
                }
                ID_ATTACHMENTS => {
                    // CF8 : les pieces jointes (polices, etc.) ne sont jamais lues en memoire.
                    skipped_attachments = skipped_attachments.saturating_add(1);
                }
                ID_CUES => {
                    let cues_size = elem_end.saturating_sub(data_start);
                    if cues_size > MAX_CUES_BYTES {
                        return Err("Cues depasse MAX_CUES_BYTES".into());
                    }
                    if let Some((track_num, _)) = &video_track {
                        cues =
                            parse_cues(&mut reader, elem_end, segment_data_start, *track_num, timestamp_scale_ns, 2)?;
                    }
                }
                ID_CLUSTER => {
                    if first_cluster_pos.is_none() {
                        first_cluster_pos = Some(pos);
                    }
                    // Si la taille du Cluster est inconnue, on s'arrete ici pour la phase d'ouverture.
                    if size.is_none() {
                        break;
                    }
                }
                _ => {
                    // Verifie que les elements arbitraires ne violent pas les bornes de profondeur
                    // s'ils sont des conteneurs inconnus : ici on les saute directement.
                }
            }
            if elem_end <= pos {
                return Err("boucle EBML detectee".into());
            }
            pos = elem_end;
        }

        let (video_track_num, track) = video_track.ok_or("aucune piste video H.264/HEVC dans le MKV")?;
        let first_cluster_pos = first_cluster_pos.ok_or("aucun Cluster dans le MKV")?;

        reader.seek(SeekFrom::Start(first_cluster_pos)).map_err(|e| format!("seek premier cluster: {e}"))?;

        Ok(Self {
            reader,
            file_len,
            segment_data_start,
            segment_end,
            first_cluster_pos,
            timestamp_scale_ns,
            video_track_num,
            track,
            cues,
            skipped_attachments,
            current_cluster_end: first_cluster_pos,
            current_cluster_ts: 0,
            elements_read: 0,
        })
    }

    /// Positionne le demultiplexeur sur le Cluster contenant l'image cle <= `target_us`.
    pub fn seek(&mut self, target_us: i64) -> Result<(), String> {
        let target_pos = if !self.cues.is_empty() {
            let mut best = self.first_cluster_pos;
            for cue in &self.cues {
                if cue.pts_us <= target_us
                    && cue.cluster_file_pos >= self.segment_data_start
                    && cue.cluster_file_pos < self.segment_end
                {
                    best = cue.cluster_file_pos;
                }
            }
            best
        } else {
            // Repli sans Cues : redemarre au premier Cluster et saute les paquets jusqu'au bon Cluster.
            self.first_cluster_pos
        };
        self.reader.seek(SeekFrom::Start(target_pos)).map_err(|e| format!("seek cluster: {e}"))?;
        self.current_cluster_end = target_pos;
        self.current_cluster_ts = 0;
        Ok(())
    }

    pub fn cue_count(&self) -> usize {
        self.cues.len()
    }

    /// Lit le prochain paquet video, ou `Ok(None)` en fin de flux.
    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>, String> {
        loop {
            let pos = stream_pos(&mut self.reader)?;
            if pos >= self.segment_end {
                return Ok(None);
            }
            self.elements_read = self.elements_read.checked_add(1).ok_or("trop d'elements")?;
            if self.elements_read > MAX_ELEMENTS_SCANNED {
                return Err("limite MAX_ELEMENTS_SCANNED depassee".into());
            }

            if pos >= self.current_cluster_end {
                let (id, size) = read_element_header(&mut self.reader, self.segment_end)?;
                let data_start = stream_pos(&mut self.reader)?;
                let elem_end = match size {
                    Some(s) => checked_end(data_start, Some(s), self.segment_end)?,
                    None => self.segment_end,
                };
                if id == ID_CLUSTER {
                    self.current_cluster_end = elem_end;
                    self.current_cluster_ts = 0;
                    continue;
                }
                if id == ID_ATTACHMENTS {
                    self.skipped_attachments = self.skipped_attachments.saturating_add(1);
                }
                if elem_end <= pos {
                    return Err("boucle EBML en lecture".into());
                }
                self.reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip seg elem: {e}"))?;
                continue;
            }

            let (id, size) = read_element_header(&mut self.reader, self.current_cluster_end)?;
            let data_start = stream_pos(&mut self.reader)?;
            let elem_end = match size {
                Some(s) => checked_end(data_start, Some(s), self.current_cluster_end)?,
                None => self.current_cluster_end,
            };

            match id {
                ID_CLUSTER_TIMESTAMP => {
                    let len = elem_end.saturating_sub(data_start);
                    self.current_cluster_ts = read_uint(&mut self.reader, len)?;
                }
                ID_SIMPLE_BLOCK => {
                    let len = elem_end.saturating_sub(data_start);
                    if let Some(pkt) = self.read_block(len, None)? {
                        return Ok(Some(pkt));
                    }
                }
                ID_BLOCK_GROUP => {
                    if let Some(pkt) = self.read_block_group(elem_end)? {
                        return Ok(Some(pkt));
                    }
                }
                _ => {
                    self.reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip cluster elem: {e}"))?;
                }
            }
        }
    }

    fn read_block_group(&mut self, end: u64) -> Result<Option<DemuxPacket>, String> {
        let mut raw_pkt: Option<DemuxPacket> = None;
        let mut has_reference = false;

        while stream_pos(&mut self.reader)? < end {
            let (id, size) = read_element_header(&mut self.reader, end)?;
            let data_start = stream_pos(&mut self.reader)?;
            let elem_end = checked_end(data_start, size, end)?;
            match id {
                ID_BLOCK => {
                    let len = elem_end.saturating_sub(data_start);
                    raw_pkt = self.read_block(len, Some(true))?;
                }
                ID_REFERENCE_BLOCK => {
                    has_reference = true;
                    self.reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip refblock: {e}"))?;
                }
                _ => {
                    self.reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip bg elem: {e}"))?;
                }
            }
        }

        if let Some(mut pkt) = raw_pkt {
            pkt.keyframe = !has_reference;
            return Ok(Some(pkt));
        }
        Ok(None)
    }

    fn read_block(&mut self, len: u64, block_group_keyframe: Option<bool>) -> Result<Option<DemuxPacket>, String> {
        if len > MAX_PACKET_BYTES as u64 {
            return Err("paquet MKV depasse MAX_PACKET_BYTES".into());
        }
        let start = stream_pos(&mut self.reader)?;
        let end = start.checked_add(len).ok_or("debordement fin bloc")?;
        if end > self.file_len {
            return Err("bloc MKV tronque".into());
        }

        let (track_num, _) = read_vint_value(&mut self.reader)?;
        let mut hdr = [0u8; 3];
        self.reader.read_exact(&mut hdr).map_err(|e| format!("en-tete bloc: {e}"))?;
        let rel_ts = i16::from_be_bytes([hdr[0], hdr[1]]);
        let flags = hdr[2];
        let lacing = (flags >> 1) & 0x03;

        if track_num != self.video_track_num {
            self.reader.seek(SeekFrom::Start(end)).map_err(|e| format!("skip autre piste: {e}"))?;
            return Ok(None);
        }
        if lacing != 0 {
            return Err("lacing non pris en charge sur piste video".into());
        }

        let payload_start = stream_pos(&mut self.reader)?;
        let payload_len = end.checked_sub(payload_start).ok_or("bloc trop court")? as usize;
        let mut data = vec![0u8; payload_len];
        self.reader.read_exact(&mut data).map_err(|e| format!("lecture payload bloc: {e}"))?;

        let raw_ts = (self.current_cluster_ts as i128).checked_add(i128::from(rel_ts)).ok_or("debordement ts")?;
        let pts_ns = raw_ts.checked_mul(i128::from(self.timestamp_scale_ns)).ok_or("debordement pts_ns")?;
        let pts_us = i64::try_from(pts_ns / 1000).map_err(|_| "pts_us hors i64")?;
        let keyframe = block_group_keyframe.unwrap_or((flags & 0x80) != 0);

        Ok(Some(DemuxPacket { data, pts_us, keyframe }))
    }
}

/// Valide un tampon EBML brut contre les limites de profondeur et de taille (test de securite).
pub fn validate_ebml_depth_and_sizes<R: Read + Seek>(reader: &mut R, end: u64, depth: usize) -> Result<(), String> {
    if depth > MAX_EBML_DEPTH {
        return Err(format!("profondeur EBML > {MAX_EBML_DEPTH}"));
    }
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        if matches!(id, ID_EBML | ID_SEGMENT | ID_INFO | ID_TRACKS | ID_TRACK_ENTRY | ID_VIDEO | ID_CLUSTER) {
            validate_ebml_depth_and_sizes(reader, elem_end, depth + 1)?;
        } else {
            reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip validate: {e}"))?;
        }
    }
    Ok(())
}

fn parse_info<R: Read + Seek>(reader: &mut R, end: u64, depth: usize) -> Result<u64, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut scale = 1_000_000u64;
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        if id == ID_TIMESTAMP_SCALE {
            scale = read_uint(reader, elem_end.saturating_sub(data_start))?;
            if scale == 0 {
                return Err("TimestampScale nul".into());
            }
        } else {
            reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip info: {e}"))?;
        }
    }
    Ok(scale)
}

fn parse_tracks<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    depth: usize,
) -> Result<Option<(u64, VideoTrackInfo)>, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut found = None;
    let mut track_count = 0usize;
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        if id == ID_TRACK_ENTRY {
            track_count += 1;
            if track_count > 64 {
                return Err("plus de 64 pistes".into());
            }
            if found.is_none() {
                found = parse_track_entry(reader, elem_end, depth + 1)?;
            } else {
                reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip track: {e}"))?;
            }
        } else {
            reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip tracks: {e}"))?;
        }
    }
    Ok(found)
}

fn parse_track_entry<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    depth: usize,
) -> Result<Option<(u64, VideoTrackInfo)>, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut track_num = 0u64;
    let mut track_type = 0u64;
    let mut codec_id = String::new();
    let mut codec_private = Vec::new();
    let mut width = 0u32;
    let mut height = 0u32;

    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        let len = elem_end.saturating_sub(data_start);
        match id {
            ID_TRACK_NUMBER => track_num = read_uint(reader, len)?,
            ID_TRACK_TYPE => track_type = read_uint(reader, len)?,
            ID_CODEC_ID => {
                if len > 256 {
                    return Err("CodecID trop long".into());
                }
                let mut buf = vec![0u8; len as usize];
                reader.read_exact(&mut buf).map_err(|e| format!("CodecID: {e}"))?;
                codec_id = String::from_utf8_lossy(&buf).into_owned();
            }
            ID_CODEC_PRIVATE => {
                if len > MAX_CODEC_PRIVATE_BYTES as u64 {
                    return Err("CodecPrivate trop grand".into());
                }
                codec_private = vec![0u8; len as usize];
                reader.read_exact(&mut codec_private).map_err(|e| format!("CodecPrivate: {e}"))?;
            }
            ID_VIDEO => {
                let (w, h) = parse_video_dims(reader, elem_end, depth + 1)?;
                width = w;
                height = h;
            }
            _ => {
                reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip track entry: {e}"))?;
            }
        }
    }

    if track_type != 1 || track_num == 0 {
        return Ok(None);
    }
    let config = match codec_id.as_str() {
        "V_MPEG4/ISO/AVC" => parse_avcc(&codec_private)?,
        "V_MPEGH/ISO/HEVC" => parse_hvcc(&codec_private)?,
        _ => return Ok(None),
    };
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err("dimensions video MKV invalides".into());
    }
    Ok(Some((track_num, VideoTrackInfo { width, height, config })))
}

fn parse_video_dims<R: Read + Seek>(reader: &mut R, end: u64, depth: usize) -> Result<(u32, u32), String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let (mut w, mut h) = (0u32, 0u32);
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        let len = elem_end.saturating_sub(data_start);
        match id {
            ID_PIXEL_WIDTH => w = u32::try_from(read_uint(reader, len)?).map_err(|_| "largeur hors u32")?,
            ID_PIXEL_HEIGHT => h = u32::try_from(read_uint(reader, len)?).map_err(|_| "hauteur hors u32")?,
            _ => {
                reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip video: {e}"))?;
            }
        }
    }
    Ok((w, h))
}

fn parse_cues<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    segment_data_start: u64,
    video_track_num: u64,
    scale_ns: u64,
    depth: usize,
) -> Result<Vec<CueEntry>, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut entries = Vec::new();
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        if id == ID_CUE_POINT {
            if entries.len() >= MAX_CUES_ENTRIES {
                return Err("Cues depasse MAX_CUES_ENTRIES".into());
            }
            if let Some(entry) =
                parse_cue_point(reader, elem_end, segment_data_start, video_track_num, scale_ns, depth + 1)?
            {
                entries.push(entry);
            }
        } else {
            reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip cues: {e}"))?;
        }
    }
    Ok(entries)
}

fn parse_cue_point<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    segment_data_start: u64,
    video_track_num: u64,
    scale_ns: u64,
    depth: usize,
) -> Result<Option<CueEntry>, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut cue_time = None;
    let mut cluster_rel = None;

    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        let len = elem_end.saturating_sub(data_start);
        match id {
            ID_CUE_TIME => cue_time = Some(read_uint(reader, len)?),
            ID_CUE_TRACK_POSITIONS => {
                if let Some(rel) = parse_cue_track_pos(reader, elem_end, video_track_num, depth + 1)? {
                    cluster_rel = Some(rel);
                }
            }
            _ => {
                reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip cue_point: {e}"))?;
            }
        }
    }

    if let (Some(t), Some(rel)) = (cue_time, cluster_rel) {
        let pts_ns = u128::from(t).checked_mul(u128::from(scale_ns)).ok_or("debordement cue pts")?;
        let pts_us = i64::try_from(pts_ns / 1000).map_err(|_| "cue pts hors i64")?;
        let cluster_file_pos = segment_data_start.checked_add(rel).ok_or("debordement cue pos")?;
        return Ok(Some(CueEntry { pts_us, cluster_file_pos }));
    }
    Ok(None)
}

fn parse_cue_track_pos<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    video_track_num: u64,
    depth: usize,
) -> Result<Option<u64>, String> {
    if depth > MAX_EBML_DEPTH {
        return Err("profondeur EBML depassee".into());
    }
    let mut track = None;
    let mut rel_pos = None;
    while stream_pos(reader)? < end {
        let (id, size) = read_element_header(reader, end)?;
        let data_start = stream_pos(reader)?;
        let elem_end = checked_end(data_start, size, end)?;
        let len = elem_end.saturating_sub(data_start);
        match id {
            ID_CUE_TRACK => track = Some(read_uint(reader, len)?),
            ID_CUE_CLUSTER_POSITION => rel_pos = Some(read_uint(reader, len)?),
            _ => {
                reader.seek(SeekFrom::Start(elem_end)).map_err(|e| format!("skip cue_tp: {e}"))?;
            }
        }
    }
    if track == Some(video_track_num) { Ok(rel_pos) } else { Ok(None) }
}

fn read_element_header<R: Read + Seek>(reader: &mut R, limit: u64) -> Result<(u32, Option<u64>), String> {
    if stream_pos(reader)? >= limit {
        return Err("fin inattendue avant en-tete EBML".into());
    }
    let id = read_ebml_id(reader)?;
    let (val, all_ones) = read_vint_value(reader)?;
    let size = if all_ones { None } else { Some(val) };
    Ok((id, size))
}

fn read_ebml_id<R: Read>(reader: &mut R) -> Result<u32, String> {
    let mut first = [0u8; 1];
    reader.read_exact(&mut first).map_err(|e| format!("id EBML: {e}"))?;
    let b0 = first[0];
    if b0 == 0 {
        return Err("id EBML nul".into());
    }
    let len = b0.leading_zeros() as usize + 1;
    if len > 4 {
        return Err("id EBML > 4 octets".into());
    }
    let mut id = u32::from(b0);
    if len > 1 {
        let mut rest = [0u8; 3];
        let slice = rest.get_mut(..len - 1).ok_or("slice id")?;
        reader.read_exact(slice).map_err(|e| format!("suite id EBML: {e}"))?;
        for &b in slice.iter() {
            id = (id << 8) | u32::from(b);
        }
    }
    Ok(id)
}

/// Lit un entier VINT EBML (valeur sans le bit marqueur + indicateur "tous bits a 1" = taille inconnue).
fn read_vint_value<R: Read>(reader: &mut R) -> Result<(u64, bool), String> {
    let mut first = [0u8; 1];
    reader.read_exact(&mut first).map_err(|e| format!("vint: {e}"))?;
    let b0 = first[0];
    if b0 == 0 {
        return Err("vint nul".into());
    }
    let len = b0.leading_zeros() as usize + 1;
    if len > 8 {
        return Err("vint > 8 octets".into());
    }
    let mask = if len == 8 { 0u8 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(b0 & mask);
    if len > 1 {
        let mut rest = [0u8; 7];
        let slice = rest.get_mut(..len - 1).ok_or("slice vint")?;
        reader.read_exact(slice).map_err(|e| format!("suite vint: {e}"))?;
        for &b in slice.iter() {
            val = (val << 8) | u64::from(b);
        }
    }
    let all_ones_val = (1u64 << (7 * len)) - 1;
    Ok((val, val == all_ones_val))
}

fn read_uint<R: Read>(reader: &mut R, len: u64) -> Result<u64, String> {
    if len > 8 {
        return Err("entier EBML > 8 octets".into());
    }
    let mut buf = [0u8; 8];
    let n = len as usize;
    let slice = buf.get_mut(8 - n..).ok_or("slice uint")?;
    reader.read_exact(slice).map_err(|e| format!("uint EBML: {e}"))?;
    Ok(u64::from_be_bytes(buf))
}

fn checked_end(start: u64, size: Option<u64>, parent_end: u64) -> Result<u64, String> {
    let end = match size {
        Some(s) => start.checked_add(s).ok_or("debordement taille EBML")?,
        None => parent_end,
    };
    if end > parent_end {
        return Err("element EBML depasse son parent".into());
    }
    Ok(end)
}

fn stream_pos<R: Seek>(reader: &mut R) -> Result<u64, String> {
    reader.stream_position().map_err(|e| format!("stream_position: {e}"))
}
