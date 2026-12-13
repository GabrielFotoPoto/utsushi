//! Demultiplexeur ISO BMFF / QuickTime MOV minimal et borne pour le spike F.2.
//! Gere `moov/trak/mdia/minf/stbl` (`stsd` avc1/hvc1/hev1, `stts`, `ctts`, `stss`, `stsc`, `stsz`, `stco`/`co64`).
//! Zero `unsafe`, zero panique, index <= 100 000 entrees / 8 Mio, paquets <= 16 Mio.

use std::io::{Read, Seek, SeekFrom};

use crate::annexb::{CodecConfig, MAX_PACKET_BYTES, parse_avcc, parse_hvcc};
use crate::ebml::{DemuxPacket, VideoTrackInfo};

pub const MAX_BOX_DEPTH: usize = 32;
pub const MAX_INDEX_ENTRIES: usize = 100_000;
pub const MAX_MOOV_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct SampleEntry {
    offset: u64,
    size: u32,
    pts_us: i64,
    keyframe: bool,
}

pub struct MovDemuxer<R> {
    reader: R,
    file_len: u64,
    pub track: VideoTrackInfo,
    samples: Vec<SampleEntry>,
    cursor: usize,
}

impl<R: Read + Seek> MovDemuxer<R> {
    pub fn open(mut reader: R) -> Result<Self, String> {
        let file_len = reader.seek(SeekFrom::End(0)).map_err(|e| format!("seek fin: {e}"))?;
        reader.seek(SeekFrom::Start(0)).map_err(|e| format!("seek debut: {e}"))?;

        let mut pos = 0u64;
        let mut found_ftyp = false;
        let mut moov_range = None;

        while pos < file_len {
            let hdr = read_box_header(&mut reader, pos, file_len)?;
            if hdr.kind == *b"ftyp" {
                found_ftyp = true;
            } else if hdr.kind == *b"moov" {
                if hdr.end.saturating_sub(hdr.payload_start) > MAX_MOOV_BYTES {
                    return Err("boite moov depasse MAX_MOOV_BYTES".into());
                }
                moov_range = Some((hdr.payload_start, hdr.end));
                break;
            }
            if hdr.end <= pos {
                return Err("boucle boites MOV".into());
            }
            pos = hdr.end;
        }

        if !found_ftyp {
            return Err("boite ftyp absente".into());
        }
        let (moov_start, moov_end) = moov_range.ok_or("boite moov absente")?;
        let (track, samples) = parse_moov(&mut reader, moov_start, moov_end, file_len, 1)?;

        Ok(Self { reader, file_len, track, samples, cursor: 0 })
    }

    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    /// Positionne sur la derniere image cle de `pts_us <= target_us`.
    pub fn seek(&mut self, target_us: i64) -> Result<(), String> {
        let mut best = 0usize;
        for (i, s) in self.samples.iter().enumerate() {
            if s.keyframe && s.pts_us <= target_us {
                best = i;
            }
        }
        self.cursor = best;
        Ok(())
    }

    pub fn next_packet(&mut self) -> Result<Option<DemuxPacket>, String> {
        let Some(&entry) = self.samples.get(self.cursor) else {
            return Ok(None);
        };
        self.cursor += 1;

        let size = entry.size as usize;
        if size > MAX_PACKET_BYTES {
            return Err("paquet MOV depasse MAX_PACKET_BYTES".into());
        }
        let end = entry.offset.checked_add(u64::from(entry.size)).ok_or("debordement offset paquet")?;
        if end > self.file_len {
            return Err("paquet MOV hors du fichier".into());
        }
        self.reader.seek(SeekFrom::Start(entry.offset)).map_err(|e| format!("seek paquet MOV: {e}"))?;
        let mut data = vec![0u8; size];
        self.reader.read_exact(&mut data).map_err(|e| format!("lecture paquet MOV: {e}"))?;
        Ok(Some(DemuxPacket { data, pts_us: entry.pts_us, keyframe: entry.keyframe }))
    }
}

#[derive(Clone, Copy)]
struct BoxHeader {
    kind: [u8; 4],
    payload_start: u64,
    end: u64,
}

fn read_box_header<R: Read + Seek>(reader: &mut R, pos: u64, parent_end: u64) -> Result<BoxHeader, String> {
    if parent_end.saturating_sub(pos) < 8 {
        return Err("en-tete de boite tronque".into());
    }
    reader.seek(SeekFrom::Start(pos)).map_err(|e| format!("seek boite: {e}"))?;
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf).map_err(|e| format!("lecture boite: {e}"))?;
    let size32 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let kind = [buf[4], buf[5], buf[6], buf[7]];

    let (size, header_len) = match size32 {
        0 => (parent_end.saturating_sub(pos), 8u64),
        1 => {
            if parent_end.saturating_sub(pos) < 16 {
                return Err("boite 64 bits tronquee".into());
            }
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).map_err(|e| format!("taille 64 bits: {e}"))?;
            (u64::from_be_bytes(ext), 16u64)
        }
        s => (u64::from(s), 8u64),
    };
    if size < header_len {
        return Err("taille de boite < en-tete".into());
    }
    let end = pos.checked_add(size).ok_or("debordement fin boite")?;
    if end > parent_end {
        return Err("boite depasse son parent".into());
    }
    Ok(BoxHeader { kind, payload_start: pos + header_len, end })
}

fn parse_moov<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    file_len: u64,
    depth: usize,
) -> Result<(VideoTrackInfo, Vec<SampleEntry>), String> {
    if depth > MAX_BOX_DEPTH {
        return Err("profondeur ISO BMFF depassee".into());
    }
    let mut pos = start;
    while pos < end {
        let hdr = read_box_header(reader, pos, end)?;
        if hdr.kind == *b"trak"
            && let Some(found) = parse_trak(reader, hdr.payload_start, hdr.end, file_len, depth + 1)?
        {
            return Ok(found);
        }
        pos = hdr.end;
    }
    Err("aucune piste video H.264/HEVC dans le MOV".into())
}

fn parse_trak<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    file_len: u64,
    depth: usize,
) -> Result<Option<(VideoTrackInfo, Vec<SampleEntry>)>, String> {
    if depth > MAX_BOX_DEPTH {
        return Err("profondeur ISO BMFF depassee".into());
    }
    let mut pos = start;
    while pos < end {
        let hdr = read_box_header(reader, pos, end)?;
        if hdr.kind == *b"mdia" {
            return parse_mdia(reader, hdr.payload_start, hdr.end, file_len, depth + 1);
        }
        pos = hdr.end;
    }
    Ok(None)
}

fn parse_mdia<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    file_len: u64,
    depth: usize,
) -> Result<Option<(VideoTrackInfo, Vec<SampleEntry>)>, String> {
    if depth > MAX_BOX_DEPTH {
        return Err("profondeur ISO BMFF depassee".into());
    }
    let mut timescale = 0u32;
    let mut is_video = false;
    let mut minf_range = None;

    let mut pos = start;
    while pos < end {
        let hdr = read_box_header(reader, pos, end)?;
        match &hdr.kind {
            b"mdhd" => timescale = parse_mdhd(reader, hdr.payload_start, hdr.end)?,
            b"hdlr" => is_video = parse_hdlr_is_video(reader, hdr.payload_start, hdr.end)?,
            b"minf" => minf_range = Some((hdr.payload_start, hdr.end)),
            _ => {}
        }
        pos = hdr.end;
    }

    if !is_video || timescale == 0 {
        return Ok(None);
    }
    let Some((minf_start, minf_end)) = minf_range else {
        return Ok(None);
    };

    let mut mpos = minf_start;
    while mpos < minf_end {
        let hdr = read_box_header(reader, mpos, minf_end)?;
        if hdr.kind == *b"stbl" {
            return parse_stbl(reader, hdr.payload_start, hdr.end, timescale, file_len, depth + 1);
        }
        mpos = hdr.end;
    }
    Ok(None)
}

fn parse_mdhd<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<u32, String> {
    let data = read_box_bytes(reader, start, end, 64)?;
    let version = *data.first().ok_or("mdhd vide")?;
    let off = if version == 1 { 20usize } else { 12usize };
    let ts = u32::from_be_bytes([
        *data.get(off).ok_or("mdhd court")?,
        *data.get(off + 1).ok_or("mdhd court")?,
        *data.get(off + 2).ok_or("mdhd court")?,
        *data.get(off + 3).ok_or("mdhd court")?,
    ]);
    Ok(ts)
}

fn parse_hdlr_is_video<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<bool, String> {
    let data = read_box_bytes(reader, start, end, 256)?;
    let handler = data.get(8..12).ok_or("hdlr court")?;
    Ok(handler == b"vide")
}

struct StscEntry {
    first_chunk: u32,
    samples_per_chunk: u32,
}

fn parse_stbl<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    timescale: u32,
    file_len: u64,
    depth: usize,
) -> Result<Option<(VideoTrackInfo, Vec<SampleEntry>)>, String> {
    if depth > MAX_BOX_DEPTH {
        return Err("profondeur ISO BMFF depassee".into());
    }
    let mut track_info: Option<VideoTrackInfo> = None;
    let mut stts: Vec<(u32, u32)> = Vec::new();
    let mut ctts: Vec<(u32, i64)> = Vec::new();
    let mut stss: Option<Vec<u32>> = None;
    let mut stsc: Vec<StscEntry> = Vec::new();
    let mut stsz: Vec<u32> = Vec::new();
    let mut chunk_offsets: Vec<u64> = Vec::new();

    let mut pos = start;
    while pos < end {
        let hdr = read_box_header(reader, pos, end)?;
        match &hdr.kind {
            b"stsd" => track_info = parse_stsd(reader, hdr.payload_start, hdr.end)?,
            b"stts" => stts = parse_stts(reader, hdr.payload_start, hdr.end)?,
            b"ctts" => ctts = parse_ctts(reader, hdr.payload_start, hdr.end)?,
            b"stss" => stss = Some(parse_stss(reader, hdr.payload_start, hdr.end)?),
            b"stsc" => stsc = parse_stsc(reader, hdr.payload_start, hdr.end)?,
            b"stsz" => stsz = parse_stsz(reader, hdr.payload_start, hdr.end)?,
            b"stco" => chunk_offsets = parse_stco(reader, hdr.payload_start, hdr.end)?,
            b"co64" => chunk_offsets = parse_co64(reader, hdr.payload_start, hdr.end)?,
            _ => {}
        }
        pos = hdr.end;
    }

    let Some(track) = track_info else {
        return Ok(None);
    };
    if stsz.is_empty() || chunk_offsets.is_empty() || stsc.is_empty() {
        return Err("tables stbl incompletes".into());
    }
    if stsz.len() > MAX_INDEX_ENTRIES {
        return Err("stsz depasse MAX_INDEX_ENTRIES".into());
    }

    // Reconstruit DTS + CTS -> PTS en microsecondes.
    let mut dts_list = Vec::with_capacity(stsz.len());
    let mut cur_dts = 0i128;
    for (count, delta) in stts {
        for _ in 0..count {
            if dts_list.len() >= stsz.len() {
                break;
            }
            dts_list.push(cur_dts);
            cur_dts = cur_dts.checked_add(i128::from(delta)).ok_or("debordement DTS")?;
        }
    }
    if dts_list.len() < stsz.len() {
        return Err("stts ne couvre pas tous les echantillons".into());
    }

    let mut cts_list = vec![0i128; stsz.len()];
    if !ctts.is_empty() {
        let mut idx = 0usize;
        for (count, offset) in ctts {
            for _ in 0..count {
                if let Some(slot) = cts_list.get_mut(idx) {
                    *slot = i128::from(offset);
                    idx += 1;
                } else {
                    break;
                }
            }
        }
    }

    // Table de keyframes.
    let mut is_key = vec![stss.is_none(); stsz.len()];
    if let Some(sync_samples) = stss {
        for s1 in sync_samples {
            if s1 >= 1
                && let Some(slot) = is_key.get_mut((s1 - 1) as usize)
            {
                *slot = true;
            }
        }
    }

    // Reconstruit les offsets de chaque echantillon a partir de stsc + stco/co64 + stsz.
    let mut samples = Vec::with_capacity(stsz.len());
    let mut sample_idx = 0usize;
    let total_chunks = chunk_offsets.len();

    for (run_idx, run) in stsc.iter().enumerate() {
        let first_chunk_0 = run.first_chunk.checked_sub(1).ok_or("stsc first_chunk = 0")? as usize;
        let next_chunk_0 = stsc
            .get(run_idx + 1)
            .and_then(|r| r.first_chunk.checked_sub(1))
            .map_or(total_chunks, |c| (c as usize).min(total_chunks));
        for chunk_idx in first_chunk_0..next_chunk_0 {
            let mut off = *chunk_offsets.get(chunk_idx).ok_or("chunk offset hors limites")?;
            for _ in 0..run.samples_per_chunk {
                let Some(&size) = stsz.get(sample_idx) else {
                    break;
                };
                if off.checked_add(u64::from(size)).ok_or("debordement offset")? > file_len {
                    return Err("echantillon MOV hors fichier".into());
                }
                let dts = *dts_list.get(sample_idx).ok_or("dts manquant")?;
                let cts = *cts_list.get(sample_idx).ok_or("cts manquant")?;
                let pts_ticks = dts.checked_add(cts).ok_or("debordement pts")?;
                let pts_us = i64::try_from(pts_ticks.saturating_mul(1_000_000) / i128::from(timescale))
                    .map_err(|_| "pts_us hors i64")?;
                let keyframe = *is_key.get(sample_idx).unwrap_or(&false);
                samples.push(SampleEntry { offset: off, size, pts_us, keyframe });
                off = off.checked_add(u64::from(size)).ok_or("debordement offset")?;
                sample_idx += 1;
            }
        }
    }

    if samples.is_empty() {
        return Err("aucun echantillon reconstruit dans le MOV".into());
    }
    Ok(Some((track, samples)))
}

fn parse_stsd<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Option<VideoTrackInfo>, String> {
    let entry_start = start.checked_add(8).ok_or("stsd debordement")?;
    if entry_start >= end {
        return Err("stsd trop court".into());
    }
    let entry = read_box_header(reader, entry_start, end)?;
    let is_avc = entry.kind == *b"avc1" || entry.kind == *b"avc3";
    let is_hevc = entry.kind == *b"hvc1" || entry.kind == *b"hev1";
    if !is_avc && !is_hevc {
        return Ok(None);
    }

    // VisualSampleEntry : 78 octets d'en-tete fixe (dimensions aux octets 24..28 dans le payload).
    let fixed_len = 78u64;
    if entry.end.saturating_sub(entry.payload_start) < fixed_len {
        return Err("VisualSampleEntry trop court".into());
    }
    let hdr_bytes = read_box_bytes(reader, entry.payload_start, entry.payload_start + fixed_len, 78)?;
    let width = u32::from(u16::from_be_bytes([*hdr_bytes.get(24).ok_or("w0")?, *hdr_bytes.get(25).ok_or("w1")?]));
    let height = u32::from(u16::from_be_bytes([*hdr_bytes.get(26).ok_or("h0")?, *hdr_bytes.get(27).ok_or("h1")?]));

    let mut pos = entry.payload_start + fixed_len;
    let mut config: Option<CodecConfig> = None;
    while pos < entry.end {
        let sub = read_box_header(reader, pos, entry.end)?;
        if is_avc && sub.kind == *b"avcC" {
            let raw = read_box_bytes(reader, sub.payload_start, sub.end, 64 * 1024)?;
            config = Some(parse_avcc(&raw)?);
            break;
        }
        if is_hevc && sub.kind == *b"hvcC" {
            let raw = read_box_bytes(reader, sub.payload_start, sub.end, 64 * 1024)?;
            config = Some(parse_hvcc(&raw)?);
            break;
        }
        pos = sub.end;
    }

    let config = config.ok_or("avcC/hvcC absent dans stsd")?;
    Ok(Some(VideoTrackInfo { width, height, config }))
}

fn parse_stts<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<(u32, u32)>, String> {
    let data = read_box_bytes(reader, start, end, 4 * 1024 * 1024)?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("stts depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 8 + i * 8;
        out.push((read_be_u32(&data, off)?, read_be_u32(&data, off + 4)?));
    }
    Ok(out)
}

fn parse_ctts<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<(u32, i64)>, String> {
    let data = read_box_bytes(reader, start, end, 4 * 1024 * 1024)?;
    let version = *data.first().ok_or("ctts vide")?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("ctts depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 8 + i * 8;
        let sample_count = read_be_u32(&data, off)?;
        let raw_off = read_be_u32(&data, off + 4)?;
        let signed_off = if version == 0 { i64::from(raw_off) } else { i64::from(raw_off as i32) };
        out.push((sample_count, signed_off));
    }
    Ok(out)
}

fn parse_stss<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<u32>, String> {
    let data = read_box_bytes(reader, start, end, 4 * 1024 * 1024)?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("stss depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(read_be_u32(&data, 8 + i * 4)?);
    }
    Ok(out)
}

fn parse_stsc<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<StscEntry>, String> {
    let data = read_box_bytes(reader, start, end, 4 * 1024 * 1024)?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("stsc depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 8 + i * 12;
        out.push(StscEntry { first_chunk: read_be_u32(&data, off)?, samples_per_chunk: read_be_u32(&data, off + 4)? });
    }
    Ok(out)
}

fn parse_stsz<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<u32>, String> {
    let data = read_box_bytes(reader, start, end, 8 * 1024 * 1024)?;
    let uniform_size = read_be_u32(&data, 4)?;
    let count = read_be_u32(&data, 8)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("stsz depasse MAX_INDEX_ENTRIES".into());
    }
    if uniform_size != 0 {
        return Ok(vec![uniform_size; count]);
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(read_be_u32(&data, 12 + i * 4)?);
    }
    Ok(out)
}

fn parse_stco<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<u64>, String> {
    let data = read_box_bytes(reader, start, end, 4 * 1024 * 1024)?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("stco depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(u64::from(read_be_u32(&data, 8 + i * 4)?));
    }
    Ok(out)
}

fn parse_co64<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Result<Vec<u64>, String> {
    let data = read_box_bytes(reader, start, end, 8 * 1024 * 1024)?;
    let count = read_be_u32(&data, 4)? as usize;
    if count > MAX_INDEX_ENTRIES {
        return Err("co64 depasse MAX_INDEX_ENTRIES".into());
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 8 + i * 8;
        let hi = u64::from(read_be_u32(&data, off)?);
        let lo = u64::from(read_be_u32(&data, off + 4)?);
        out.push((hi << 32) | lo);
    }
    Ok(out)
}

fn read_box_bytes<R: Read + Seek>(reader: &mut R, start: u64, end: u64, max: u64) -> Result<Vec<u8>, String> {
    let len = end.saturating_sub(start);
    if len > max {
        return Err("taille de boite depasse la borne".into());
    }
    reader.seek(SeekFrom::Start(start)).map_err(|e| format!("seek box bytes: {e}"))?;
    let mut buf = vec![0u8; len as usize];
    reader.read_exact(&mut buf).map_err(|e| format!("read box bytes: {e}"))?;
    Ok(buf)
}

fn read_be_u32(data: &[u8], off: usize) -> Result<u32, String> {
    Ok(u32::from_be_bytes([
        *data.get(off).ok_or("u32 hors limites")?,
        *data.get(off + 1).ok_or("u32 hors limites")?,
        *data.get(off + 2).ok_or("u32 hors limites")?,
        *data.get(off + 3).ok_or("u32 hors limites")?,
    ]))
}
