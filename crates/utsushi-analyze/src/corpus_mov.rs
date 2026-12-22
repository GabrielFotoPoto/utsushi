//! Corpus déterministe de fichiers MOV synthétiques et mutés (sous-lot F.2b, >= 50 cas).
//!
//! Généré entièrement par du code (aucune donnée personnelle ni média réel, noms `ZZ-TEST-*`).
//! Compilé uniquement avec la fonctionnalité `corpus`.

use crate::demux_mov::DemuxError;
use crate::limits::{
    MAX_BOX_DEPTH, MAX_CODEC_PRIVATE_BYTES, MAX_DEMUX_MOOV_BYTES, MAX_INDEX_ENTRIES, MAX_PACKET_BYTES,
};
use utsushi_ipc::limits::MAX_TRACKS;

/// Résultat attendu du démultiplexeur MOV sur un échantillon du corpus CF2b-3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovExpected {
    /// Erreur exacte attendue (`CorruptMedia` ou `LimitExceeded`).
    Error(DemuxError),
    /// Une erreur typée quelconque (`CorruptMedia` ou `LimitExceeded`).
    AnyError,
}

pub struct MovSample {
    pub name: String,
    pub bytes: Vec<u8>,
    pub expected: MovExpected,
}

/// Options de construction d'un MOV synthétique valide.
#[derive(Debug, Clone)]
pub struct SynthMovSpec {
    pub codec_fourcc: [u8; 4],
    pub config_fourcc: [u8; 4],
    pub config_bytes: Vec<u8>,
    pub width: u16,
    pub height: u16,
    pub timescale: u32,
    pub frame_delta: u32,
    pub frame_count: u32,
    /// Décalages CTS par image (répétés cycliquement). Si vide, pas de boîte `ctts`.
    pub ctts_pattern: Vec<i32>,
    /// Version de `ctts` (0 ou 1).
    pub ctts_version: u8,
    /// Intervalle entre images clés (ex. 30 = toutes les 30 images).
    pub keyframe_interval: u32,
    /// `true` pour placer `moov` après `mdat`.
    pub moov_at_end: bool,
    /// `true` pour utiliser `co64` au lieu de `stco`.
    pub use_co64: bool,
    /// Décalage `edts`/`elst` simple (en ticks média, >= 0) si présent.
    pub simple_edts_media_time: Option<i32>,
    /// Vraies images (données, image clé), à la place des images fictives ; `frame_count` et `keyframe_interval` ne
    /// servent alors plus.
    pub samples: Vec<(Vec<u8>, bool)>,
}

impl Default for SynthMovSpec {
    fn default() -> Self {
        // 10 s à 30 fps (timescale 30000, delta 1000 = 33 333 us), GOP 60 (keyframe toutes les 2 s), B-frames.
        Self {
            codec_fourcc: *b"avc1",
            config_fourcc: *b"avcC",
            // Minimal avcC synthétique (version=1, profile=66, compat=0, level=31, nal_len_minus_1=3, 1 SPS, 1 PPS)
            config_bytes: vec![
                0x01, 0x42, 0x00, 0x1F, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x42, 0x00, 0x1F, 0x01, 0x00, 0x02, 0x68, 0xCE,
            ],
            width: 1920,
            height: 1080,
            timescale: 30_000,
            frame_delta: 1_000,
            frame_count: 300,
            // Motif de 3 images (I/P, P, B) : en ordre de décodage (dts 0, 1000, 2000) ->
            // pts_raw (1000, 3000, 2000) ; avec edts media_time=1000 -> pts (0, 2000, 1000).
            // En ordre de présentation : (0, 1000, 2000, 3000, ...), 0 doublon et 0 inversion.
            ctts_pattern: vec![1_000, 2_000, 0],
            ctts_version: 0,
            keyframe_interval: 60,
            moov_at_end: true,
            use_co64: false,
            simple_edts_media_time: Some(1_000),
            samples: Vec::new(),
        }
    }
}

pub fn mov_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

pub fn full_box(kind: &[u8; 4], version: u8, flags: [u8; 3], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.push(version);
    payload.extend_from_slice(&flags);
    payload.extend_from_slice(body);
    mov_box(kind, &payload)
}

pub fn ftyp_mov() -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(b"qt  ");
    payload.extend_from_slice(&0x0000_0200u32.to_be_bytes());
    payload.extend_from_slice(b"qt  ");
    mov_box(b"ftyp", &payload)
}

fn build_mvhd(timescale: u32, duration: u32) -> Vec<u8> {
    let mut body = vec![0u8; 96];
    body[8..12].copy_from_slice(&timescale.to_be_bytes());
    body[12..16].copy_from_slice(&duration.to_be_bytes());
    full_box(b"mvhd", 0, [0, 0, 0], &body)
}

pub fn build_mdhd(timescale: u32, duration: u32) -> Vec<u8> {
    let mut body = vec![0u8; 20];
    body[8..12].copy_from_slice(&timescale.to_be_bytes());
    body[12..16].copy_from_slice(&duration.to_be_bytes());
    full_box(b"mdhd", 0, [0, 0, 0], &body)
}

pub fn build_hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![0u8; 21];
    body[4..8].copy_from_slice(handler);
    full_box(b"hdlr", 0, [0, 0, 0], &body)
}

fn build_stsd_entry(spec: &SynthMovSpec) -> Vec<u8> {
    let mut visual = vec![0u8; 78];
    visual[24..26].copy_from_slice(&spec.width.to_be_bytes());
    visual[26..28].copy_from_slice(&spec.height.to_be_bytes());
    let cfg = mov_box(&spec.config_fourcc, &spec.config_bytes);
    visual.extend_from_slice(&cfg);
    mov_box(&spec.codec_fourcc, &visual)
}

fn build_stsd(spec: &SynthMovSpec) -> Vec<u8> {
    let entry = build_stsd_entry(spec);
    let mut body = Vec::with_capacity(4 + entry.len());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&entry);
    full_box(b"stsd", 0, [0, 0, 0], &body)
}

/// MOV valide avec deux descriptions `stsd` existantes et un `stsc` pointant sur `stsc_desc_idx`.
pub fn multi_stsd_description_mov(stsc_desc_idx: u32) -> Vec<u8> {
    let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
    let entry1 = build_stsd_entry(&spec);
    let entry2 = build_stsd_entry(&spec);
    let mut stsd_body = Vec::with_capacity(4 + entry1.len() + entry2.len());
    stsd_body.extend_from_slice(&2u32.to_be_bytes());
    stsd_body.extend_from_slice(&entry1);
    stsd_body.extend_from_slice(&entry2);
    let stsd = full_box(b"stsd", 0, [0, 0, 0], &stsd_body);

    let ftyp = ftyp_mov();
    let payload = [0u8, 0, 0, 8, 0x65, 0x88, 0x84, 0x21, 0, 0, 0, 0];
    let mdat = mov_box(b"mdat", &payload);
    let mdat_data = (ftyp.len() + 8) as u32;

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&stsd);
    stbl_payload.extend_from_slice(&build_stts(1, 1_000));
    stbl_payload.extend_from_slice(&build_stsc_entries(&[(1, 1, stsc_desc_idx)]));
    stbl_payload.extend_from_slice(&build_stsz(&[payload.len() as u32]));
    stbl_payload.extend_from_slice(&build_stco_list(&[mdat_data]));
    let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));

    let mut mdia_payload = build_mdhd(30_000, 1_000);
    mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
    mdia_payload.extend_from_slice(&minf);
    let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));

    let mut moov_payload = build_mvhd(30_000, 1_000);
    moov_payload.extend_from_slice(&trak);
    [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat()
}

fn build_stts(frame_count: u32, frame_delta: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(12);
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&frame_count.to_be_bytes());
    body.extend_from_slice(&frame_delta.to_be_bytes());
    full_box(b"stts", 0, [0, 0, 0], &body)
}

fn build_ctts(frame_count: u32, pattern: &[i32], version: u8) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + (frame_count as usize) * 8);
    body.extend_from_slice(&frame_count.to_be_bytes());
    for i in 0..frame_count as usize {
        let offset = pattern[i % pattern.len()];
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&offset.to_be_bytes());
    }
    full_box(b"ctts", version, [0, 0, 0], &body)
}

fn build_stss(is_key: &[bool]) -> Vec<u8> {
    let indices: Vec<u32> = (1..).zip(is_key).filter(|(_, is_key)| **is_key).map(|(index, _)| index).collect();
    let mut body = Vec::with_capacity(4 + indices.len() * 4);
    body.extend_from_slice(&(indices.len() as u32).to_be_bytes());
    for i in indices {
        body.extend_from_slice(&i.to_be_bytes());
    }
    full_box(b"stss", 0, [0, 0, 0], &body)
}

fn build_stsc(samples_per_chunk: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(16);
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&samples_per_chunk.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes());
    full_box(b"stsc", 0, [0, 0, 0], &body)
}

fn build_stsz(sample_sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + sample_sizes.len() * 4);
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&(sample_sizes.len() as u32).to_be_bytes());
    for &sz in sample_sizes {
        body.extend_from_slice(&sz.to_be_bytes());
    }
    full_box(b"stsz", 0, [0, 0, 0], &body)
}

fn build_chunk_offsets(offset: u64, use_co64: bool) -> Vec<u8> {
    if use_co64 {
        let mut body = Vec::with_capacity(12);
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&offset.to_be_bytes());
        full_box(b"co64", 0, [0, 0, 0], &body)
    } else {
        let mut body = Vec::with_capacity(8);
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&(offset as u32).to_be_bytes());
        full_box(b"stco", 0, [0, 0, 0], &body)
    }
}

pub fn build_elst(entries: &[(u32, i32, i16, i16)]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + entries.len() * 12);
    body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for &(seg_dur, media_time, rate_int, rate_frac) in entries {
        body.extend_from_slice(&seg_dur.to_be_bytes());
        body.extend_from_slice(&media_time.to_be_bytes());
        body.extend_from_slice(&rate_int.to_be_bytes());
        body.extend_from_slice(&rate_frac.to_be_bytes());
    }
    let elst = full_box(b"elst", 0, [0, 0, 0], &body);
    mov_box(b"edts", &elst)
}

/// NALU length-prefixed plausibles, sans vraie image.
fn fake_samples(spec: &SynthMovSpec) -> Vec<(Vec<u8>, bool)> {
    let mut samples = Vec::with_capacity(spec.frame_count as usize);
    let step = spec.keyframe_interval.max(1);
    let is_hevc = spec.codec_fourcc == *b"hvc1" || spec.codec_fourcc == *b"hev1";
    for i in 0..spec.frame_count {
        let is_key = i % step == 0;
        // NALU AVCC/HVCC length-prefixed (préfixe 4 octets BE = 8 octets de NALU) :
        // - H.264 : 0x65 (IDR slice, type 5) pour image clé, 0x41 (slice non-IDR, type 1) sinon.
        // - HEVC  : [0x26, 0x01] (IDR_W_RADL, type 19, tid=1) pour image clé, [0x02, 0x01] (TRAIL_R, type 1) sinon.
        let mut pkt = Vec::with_capacity(12);
        pkt.extend_from_slice(&8u32.to_be_bytes());
        if is_hevc {
            if is_key {
                pkt.extend_from_slice(&[0x26, 0x01, 0xAF, 0x08]);
            } else {
                pkt.extend_from_slice(&[0x02, 0x01, 0xAF, 0x04]);
            }
        } else if is_key {
            pkt.extend_from_slice(&[0x65, 0x88, 0x84, 0x21]);
        } else {
            pkt.extend_from_slice(&[0x41, 0x9A, 0x24, 0x6C]);
        }
        pkt.extend_from_slice(&i.to_be_bytes());
        samples.push((pkt, is_key));
    }
    samples
}

/// Construit un fichier MOV synthétique complet avec NALU length-prefixed plausibles (H.264 ou HEVC).
pub fn build_synth_mov(spec: &SynthMovSpec) -> Vec<u8> {
    let samples = if spec.samples.is_empty() { fake_samples(spec) } else { spec.samples.clone() };
    let frame_count = samples.len() as u32;
    let sample_sizes: Vec<u32> = samples.iter().map(|(data, _)| data.len() as u32).collect();
    let is_key: Vec<bool> = samples.iter().map(|(_, is_key)| *is_key).collect();
    let mdat_payload = samples.into_iter().flat_map(|(data, _)| data).collect::<Vec<u8>>();

    let ftyp = ftyp_mov();
    let mdat = mov_box(b"mdat", &mdat_payload);

    let make_moov = |mdat_data_offset: u64| -> Vec<u8> {
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(spec));
        stbl_payload.extend_from_slice(&build_stts(frame_count, spec.frame_delta));
        if !spec.ctts_pattern.is_empty() {
            stbl_payload.extend_from_slice(&build_ctts(frame_count, &spec.ctts_pattern, spec.ctts_version));
        }
        stbl_payload.extend_from_slice(&build_stss(&is_key));
        stbl_payload.extend_from_slice(&build_stsc(frame_count));
        stbl_payload.extend_from_slice(&build_stsz(&sample_sizes));
        stbl_payload.extend_from_slice(&build_chunk_offsets(mdat_data_offset, spec.use_co64));
        let stbl = mov_box(b"stbl", &stbl_payload);
        let minf = mov_box(b"minf", &stbl);

        let total_ticks = frame_count.saturating_mul(spec.frame_delta);
        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&build_mdhd(spec.timescale, total_ticks));
        mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
        mdia_payload.extend_from_slice(&minf);
        let mdia = mov_box(b"mdia", &mdia_payload);

        let mut trak_payload = Vec::new();
        if let Some(media_time) = spec.simple_edts_media_time {
            trak_payload.extend_from_slice(&build_elst(&[(total_ticks, media_time, 1, 0)]));
        }
        trak_payload.extend_from_slice(&mdia);
        let trak = mov_box(b"trak", &trak_payload);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&build_mvhd(spec.timescale, total_ticks));
        moov_payload.extend_from_slice(&trak);
        mov_box(b"moov", &moov_payload)
    };

    if spec.moov_at_end {
        let mdat_data_offset = (ftyp.len() + 8) as u64;
        let moov = make_moov(mdat_data_offset);
        let mut out = Vec::with_capacity(ftyp.len() + mdat.len() + moov.len());
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&mdat);
        out.extend_from_slice(&moov);
        out
    } else {
        // Deux passes pour connaître la taille exacte de `moov` avant `mdat`.
        let dummy_moov = make_moov(0);
        let mdat_data_offset = (ftyp.len() + dummy_moov.len() + 8) as u64;
        let moov = make_moov(mdat_data_offset);
        let mut out = Vec::with_capacity(ftyp.len() + moov.len() + mdat.len());
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&mdat);
        out
    }
}

/// Fichier de référence `ZZ-TEST-1080p.mov` (H.264, B-frames, `moov` en fin de fichier, `edts` simple).
pub fn reference_mov_h264() -> Vec<u8> {
    build_synth_mov(&SynthMovSpec::default())
}

/// Fichier de référence `ZZ-TEST-1080p-hevc.mov` (HEVC `hvc1` + `hvcC`, B-frames `ctts` v1, `moov` au début, `co64`).
pub fn reference_mov_hevc() -> Vec<u8> {
    build_synth_mov(&SynthMovSpec {
        codec_fourcc: *b"hvc1",
        config_fourcc: *b"hvcC",
        config_bytes: vec![
            0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5D, 0xF0, 0x00, 0xFC, 0xFD, 0xF8,
            0xF8, 0x00, 0x00, 0x0F, 0x00,
        ],
        ctts_pattern: vec![0, 1_000, -1_000],
        ctts_version: 1,
        moov_at_end: false,
        use_co64: true,
        simple_edts_media_time: None,
        ..SynthMovSpec::default()
    })
}

/// Fichier MOV fragmenté (`moof` en racine) : `ZZ-TEST-frag.mov`.
pub fn fragmented_mov_moof() -> Vec<u8> {
    let mut base = build_synth_mov(&SynthMovSpec {
        frame_count: 4,
        moov_at_end: false,
        simple_edts_media_time: None,
        ..SynthMovSpec::default()
    });
    base.extend_from_slice(&mov_box(b"moof", &[0u8; 16]));
    base
}

/// Fichier MOV fragmenté (`mvex` dans `moov`).
pub fn fragmented_mov_mvex() -> Vec<u8> {
    let ftyp = ftyp_mov();
    let mut moov_payload = build_mvhd(30_000, 30_000);
    moov_payload.extend_from_slice(&mov_box(b"mvex", &[0u8; 8]));
    let moov = mov_box(b"moov", &moov_payload);
    [ftyp, moov].concat()
}

/// Fichier MOV avec liste d'édition multi-segments : `ZZ-TEST-edts-multi.mov`.
pub fn edts_multi_segment_mov() -> Vec<u8> {
    let spec = SynthMovSpec { frame_count: 4, simple_edts_media_time: None, ..SynthMovSpec::default() };
    let ftyp = ftyp_mov();
    let mdat = mov_box(b"mdat", &[0u8; 48]);
    let mdat_off = (ftyp.len() + 8) as u64;

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&build_stsd(&spec));
    stbl_payload.extend_from_slice(&build_stts(4, 1000));
    stbl_payload.extend_from_slice(&build_stsc(4));
    stbl_payload.extend_from_slice(&build_stsz(&[12, 12, 12, 12]));
    stbl_payload.extend_from_slice(&build_chunk_offsets(mdat_off, false));
    let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));

    let mut mdia_payload = build_mdhd(30_000, 4_000);
    mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
    mdia_payload.extend_from_slice(&minf);

    let mut trak_payload = build_elst(&[(2_000, 0, 1, 0), (2_000, 2_000, 1, 0)]);
    trak_payload.extend_from_slice(&mov_box(b"mdia", &mdia_payload));

    let mut moov_payload = build_mvhd(30_000, 4_000);
    moov_payload.extend_from_slice(&mov_box(b"trak", &trak_payload));
    [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat()
}

/// Fichier MOV avec changement de cadence dans `elst` (`media_rate != 1.0`).
pub fn edts_rate_change_mov() -> Vec<u8> {
    let spec = SynthMovSpec { frame_count: 4, simple_edts_media_time: None, ..SynthMovSpec::default() };
    let ftyp = ftyp_mov();
    let mdat = mov_box(b"mdat", &[0u8; 48]);
    let mdat_off = (ftyp.len() + 8) as u64;

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&build_stsd(&spec));
    stbl_payload.extend_from_slice(&build_stts(4, 1000));
    stbl_payload.extend_from_slice(&build_stsc(4));
    stbl_payload.extend_from_slice(&build_stsz(&[12, 12, 12, 12]));
    stbl_payload.extend_from_slice(&build_chunk_offsets(mdat_off, false));
    let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));

    let mut mdia_payload = build_mdhd(30_000, 4_000);
    mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
    mdia_payload.extend_from_slice(&minf);

    let mut trak_payload = build_elst(&[(4_000, 0, 2, 0)]);
    trak_payload.extend_from_slice(&mov_box(b"mdia", &mdia_payload));

    let mut moov_payload = build_mvhd(30_000, 4_000);
    moov_payload.extend_from_slice(&mov_box(b"trak", &trak_payload));
    [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat()
}

/// Fichier MOV avec un codec non pris en charge (ex. ProRes `apch`).
pub fn unsupported_codec_mov() -> Vec<u8> {
    build_synth_mov(&SynthMovSpec {
        codec_fourcc: *b"apch",
        config_fourcc: *b"colr",
        config_bytes: vec![0u8; 8],
        frame_count: 4,
        simple_edts_media_time: None,
        ..SynthMovSpec::default()
    })
}

/// Construit un MOV minimal dont les tables `stbl` et la position des échantillons sont personnalisables.
fn build_custom_stbl_mov(
    mdat_payload: &[u8],
    stts: Vec<u8>,
    ctts: Option<Vec<u8>>,
    stsc: Vec<u8>,
    stsz: Vec<u8>,
    chunk_offsets: Vec<u8>,
) -> Vec<u8> {
    let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
    let ftyp = ftyp_mov();
    let mdat = mov_box(b"mdat", mdat_payload);

    let mut stbl_payload = Vec::new();
    stbl_payload.extend_from_slice(&build_stsd(&spec));
    stbl_payload.extend_from_slice(&stts);
    if let Some(ctts_box) = ctts {
        stbl_payload.extend_from_slice(&ctts_box);
    }
    stbl_payload.extend_from_slice(&stsc);
    stbl_payload.extend_from_slice(&stsz);
    stbl_payload.extend_from_slice(&chunk_offsets);
    let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));

    let mut mdia_payload = build_mdhd(30_000, 4_000);
    mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
    mdia_payload.extend_from_slice(&minf);
    let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));

    let mut moov_payload = build_mvhd(30_000, 4_000);
    moov_payload.extend_from_slice(&trak);
    [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat()
}

fn build_stsc_entries(entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + entries.len() * 12);
    body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for &(first_chunk, spc, desc_idx) in entries {
        body.extend_from_slice(&first_chunk.to_be_bytes());
        body.extend_from_slice(&spc.to_be_bytes());
        body.extend_from_slice(&desc_idx.to_be_bytes());
    }
    full_box(b"stsc", 0, [0, 0, 0], &body)
}

fn build_stco_list(offsets: &[u32]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + offsets.len() * 4);
    body.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
    for &off in offsets {
        body.extend_from_slice(&off.to_be_bytes());
    }
    full_box(b"stco", 0, [0, 0, 0], &body)
}

/// Cas d'erreur de cohérence de tables (point 3) : `stts` excédentaire, `ctts` incomplet/excédentaire,
/// `stsc` excédentaire ou identifiant `stsd` invalide.
pub fn inconsistent_table_mov_cases() -> Vec<(&'static str, Vec<u8>)> {
    let mdat_off = (ftyp_mov().len() + 8) as u32;
    let payload = vec![0u8; 48];
    let stsz_4 = build_stsz(&[12, 12, 12, 12]);
    let stco_1 = build_stco_list(&[mdat_off]);
    let stco_2 = build_stco_list(&[mdat_off, mdat_off + 24]);

    vec![
        (
            "stts-excedentaire",
            build_custom_stbl_mov(&payload, build_stts(5, 1000), None, build_stsc(4), stsz_4.clone(), stco_1.clone()),
        ),
        (
            "stts-incomplet",
            build_custom_stbl_mov(&payload, build_stts(3, 1000), None, build_stsc(4), stsz_4.clone(), stco_1.clone()),
        ),
        (
            "ctts-incomplet",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                Some(build_ctts(2, &[1000, 0], 0)),
                build_stsc(4),
                stsz_4.clone(),
                stco_1.clone(),
            ),
        ),
        (
            "ctts-excedentaire",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                Some(build_ctts(6, &[1000, 0], 0)),
                build_stsc(4),
                stsz_4.clone(),
                stco_1.clone(),
            ),
        ),
        (
            "stsc-excedentaire",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(1, 3, 1), (2, 3, 1)]),
                stsz_4.clone(),
                stco_2.clone(),
            ),
        ),
        (
            "stsc-entree-en-trop-apres-total",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(1, 4, 1), (2, 1, 1)]),
                stsz_4.clone(),
                stco_2.clone(),
            ),
        ),
        (
            "stsc-desc-idx-zero",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(1, 4, 0)]),
                stsz_4.clone(),
                stco_1.clone(),
            ),
        ),
        (
            "stsc-desc-idx-invalide",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(1, 4, 2)]),
                stsz_4.clone(),
                stco_1.clone(),
            ),
        ),
        (
            "stsc-first-chunk-non-croissant",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(1, 2, 1), (1, 2, 1)]),
                stsz_4.clone(),
                stco_2,
            ),
        ),
        (
            "stsc-first-chunk-debut-non-1",
            build_custom_stbl_mov(
                &payload,
                build_stts(4, 1000),
                None,
                build_stsc_entries(&[(2, 4, 1)]),
                stsz_4,
                stco_1,
            ),
        ),
    ]
}

/// Cas d'erreur de bornes `mdat` (point 4) : échantillon dans `ftyp`, dans l'en-tête `mdat`,
/// chevauchant la fin de `mdat`, ou pointant dans `moov`.
pub fn out_of_mdat_mov_cases() -> Vec<(&'static str, Vec<u8>)> {
    let ftyp_len = ftyp_mov().len() as u32;
    let mdat_payload_len = 24u32;
    let mdat_start = ftyp_len;
    let mdat_payload_start = ftyp_len + 8;
    let moov_start = mdat_payload_start + mdat_payload_len;
    let payload = vec![0u8; mdat_payload_len as usize];
    let stts_1 = build_stts(1, 1000);
    let stsc_1 = build_stsc(1);
    let stsz_1 = build_stsz(&[12]);

    vec![
        (
            "sample-dans-ftyp",
            build_custom_stbl_mov(
                &payload,
                stts_1.clone(),
                None,
                stsc_1.clone(),
                stsz_1.clone(),
                build_stco_list(&[0]),
            ),
        ),
        (
            "sample-dans-entete-mdat",
            build_custom_stbl_mov(
                &payload,
                stts_1.clone(),
                None,
                stsc_1.clone(),
                stsz_1.clone(),
                build_stco_list(&[mdat_start]),
            ),
        ),
        (
            "sample-chevauche-fin-mdat",
            build_custom_stbl_mov(
                &payload,
                stts_1.clone(),
                None,
                stsc_1.clone(),
                stsz_1.clone(),
                build_stco_list(&[moov_start - 4]),
            ),
        ),
        (
            "sample-dans-moov",
            build_custom_stbl_mov(&payload, stts_1, None, stsc_1, stsz_1, build_stco_list(&[moov_start + 8])),
        ),
    ]
}

/// Retourne un corpus déterministe d'au moins 50 fichiers MOV synthétiques mutés (CF2b-3).
/// Chaque cas doit renvoyer une erreur typée (`CorruptMedia` ou `LimitExceeded`), sans `UnsupportedFormat` ni succès.
pub fn mov_samples() -> Vec<MovSample> {
    let mut out = Vec::with_capacity(64);
    let mut push = |name: &str, bytes: Vec<u8>, expected: MovExpected| {
        out.push(MovSample { name: format!("ZZ-TEST-mov-{name}"), bytes, expected });
    };

    // 1-3 : en-têtes absents ou tronqués
    push("vide", Vec::new(), MovExpected::Error(DemuxError::Truncated));
    push("trop-court-4", b"ftyp".to_vec(), MovExpected::Error(DemuxError::Truncated));
    push("sans-moov", ftyp_mov(), MovExpected::Error(DemuxError::MissingMoov));

    // 10 : profondeur > 32 (boîtes conteneurs imbriquées sur 36 niveaux dans moov)
    {
        let mut nested = mov_box(b"free", &[]);
        for _ in 0..(MAX_BOX_DEPTH + 4) {
            nested = mov_box(b"udta", &nested);
        }
        let mut moov_payload = build_mvhd(30_000, 30_000);
        moov_payload.extend_from_slice(&nested);
        let bytes = [ftyp_mov(), mov_box(b"moov", &moov_payload)].concat();
        push("profondeur-36", bytes, MovExpected::Error(DemuxError::NestingTooDeep));
    }

    // 11 : > 64 pistes (65 boîtes trak dans moov)
    {
        let mut moov_payload = build_mvhd(30_000, 30_000);
        for _ in 0..=(usize::from(MAX_TRACKS)) {
            moov_payload.extend_from_slice(&mov_box(b"trak", &[]));
        }
        let bytes = [ftyp_mov(), mov_box(b"moov", &moov_payload)].concat();
        push("trop-de-pistes-65", bytes, MovExpected::Error(DemuxError::TooManyTracks));
    }

    // 12 : moov > 8 Mio (taille 64 bits falsifiée)
    {
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        bytes.extend_from_slice(&(MAX_DEMUX_MOOV_BYTES + 1024).to_be_bytes());
        push("moov-trop-gros", bytes, MovExpected::AnyError);
    }

    // 13 : moov > 8 Mio réel (en-tête cohérent avec la taille annoncée dans un fichier virtuel ? Non, on vérifie
    // aussi avec une boîte size=16+8Mio+1 tronquée ET avec stbl > 8 Mio / > 100 000 entrées dans stsz)
    {
        // stsz annonçant MAX_INDEX_ENTRIES + 1 entrées (taille fixe sample_size = 12) : pas besoin de 400 Ko !
        let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
        let ftyp = ftyp_mov();
        let mdat = mov_box(b"mdat", &[0u8; 16]);
        let mut stsz_body = Vec::new();
        stsz_body.extend_from_slice(&12u32.to_be_bytes()); // taille constante
        stsz_body.extend_from_slice(&(MAX_INDEX_ENTRIES + 1).to_be_bytes());
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(&spec));
        stbl_payload.extend_from_slice(&build_stts(1, 1000));
        stbl_payload.extend_from_slice(&build_stsc(1));
        stbl_payload.extend_from_slice(&full_box(b"stsz", 0, [0, 0, 0], &stsz_body));
        stbl_payload.extend_from_slice(&build_chunk_offsets((ftyp.len() + 8) as u64, false));
        let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));
        let mut mdia_payload = build_mdhd(30_000, 1000);
        mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
        mdia_payload.extend_from_slice(&minf);
        let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));
        let mut moov_payload = build_mvhd(30_000, 1000);
        moov_payload.extend_from_slice(&trak);
        push(
            "stsz-100001-entrees",
            [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat(),
            MovExpected::Error(DemuxError::IndexTooLarge),
        );
    }

    // 14 : stts > 100 000 entrées (count falsifié)
    {
        let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
        let ftyp = ftyp_mov();
        let mdat = mov_box(b"mdat", &[0u8; 16]);
        let mut stts_body = Vec::new();
        stts_body.extend_from_slice(&(MAX_INDEX_ENTRIES + 1).to_be_bytes());
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(&spec));
        stbl_payload.extend_from_slice(&full_box(b"stts", 0, [0, 0, 0], &stts_body));
        stbl_payload.extend_from_slice(&build_stsc(1));
        stbl_payload.extend_from_slice(&build_stsz(&[12]));
        stbl_payload.extend_from_slice(&build_chunk_offsets((ftyp.len() + 8) as u64, false));
        let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));
        let mut mdia_payload = build_mdhd(30_000, 1000);
        mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
        mdia_payload.extend_from_slice(&minf);
        let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));
        let mut moov_payload = build_mvhd(30_000, 1000);
        moov_payload.extend_from_slice(&trak);
        push(
            "stts-count-geante",
            [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat(),
            MovExpected::Error(DemuxError::IndexTooLarge),
        );
    }

    // 15 : paquet > 16 Mio (stsz annonce MAX_PACKET_BYTES + 1)
    {
        let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
        let ftyp = ftyp_mov();
        let mdat = mov_box(b"mdat", &[0u8; 16]);
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(&spec));
        stbl_payload.extend_from_slice(&build_stts(1, 1000));
        stbl_payload.extend_from_slice(&build_stsc(1));
        stbl_payload.extend_from_slice(&build_stsz(&[(MAX_PACKET_BYTES as u32) + 1]));
        stbl_payload.extend_from_slice(&build_chunk_offsets((ftyp.len() + 8) as u64, false));
        let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));
        let mut mdia_payload = build_mdhd(30_000, 1000);
        mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
        mdia_payload.extend_from_slice(&minf);
        let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));
        let mut moov_payload = build_mvhd(30_000, 1000);
        moov_payload.extend_from_slice(&trak);
        push(
            "paquet-trop-gros",
            [ftyp, mdat, mov_box(b"moov", &moov_payload)].concat(),
            MovExpected::Error(DemuxError::PacketTooLarge),
        );
    }

    // 16 : CodecPrivate (avcC) > 64 Kio
    {
        let spec = SynthMovSpec {
            config_bytes: vec![0xAA; MAX_CODEC_PRIVATE_BYTES + 1],
            frame_count: 1,
            simple_edts_media_time: None,
            ..SynthMovSpec::default()
        };
        push("avcc-trop-gros", build_synth_mov(&spec), MovExpected::Error(DemuxError::CodecPrivateTooLarge));
    }

    // 17-22 : tailles de boîtes falsifiées et atomes bouclés
    {
        // taille < 8 (size = 4)
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&4u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        push("taille-inferieure-entete", bytes, MovExpected::Error(DemuxError::InvalidBoxSize));
    }
    {
        // taille étendue 64 bits < 16 (size = 1, ext = 8)
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        bytes.extend_from_slice(&8u64.to_be_bytes());
        push("taille64-invalide", bytes, MovExpected::Error(DemuxError::InvalidBoxSize));
    }
    {
        // taille étendue 64 bits tronquée
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        bytes.extend_from_slice(&[0u8; 4]);
        push("taille64-tronquee", bytes, MovExpected::Error(DemuxError::Truncated));
    }
    {
        // boîte dépassant la fin du fichier (size = u32::MAX)
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&u32::MAX.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        push("taille-u32-max", bytes, MovExpected::Error(DemuxError::BoxOverflow));
    }
    {
        // taille étendue 64 bits = u64::MAX (débordement arithmétique)
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(b"moov");
        bytes.extend_from_slice(&u64::MAX.to_be_bytes());
        push("taille-u64-max", bytes, MovExpected::Error(DemuxError::BoxOverflow));
    }
    {
        // boîte de taille 0 (boucle potentielle si mal gérée) suivie d'octets
        let mut bytes = ftyp_mov();
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(b"free");
        push("boite-taille-zero-sans-moov", bytes, MovExpected::Error(DemuxError::MissingMoov));
    }

    // 23-26 : erreurs de métadonnées (timescale=0, dimensions nulles, offset hors fichier, duplicate stbl)
    {
        let spec =
            SynthMovSpec { timescale: 0, frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
        push("timescale-zero", build_synth_mov(&spec), MovExpected::Error(DemuxError::ZeroTimescale));
    }
    {
        let spec = SynthMovSpec {
            width: 0,
            height: 1080,
            frame_count: 1,
            simple_edts_media_time: None,
            ..SynthMovSpec::default()
        };
        push("dimensions-invalides", build_synth_mov(&spec), MovExpected::Error(DemuxError::InvalidDimensions));
    }
    {
        let spec = SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() };
        let ftyp = ftyp_mov();
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(&spec));
        stbl_payload.extend_from_slice(&build_stts(1, 1000));
        stbl_payload.extend_from_slice(&build_stsc(1));
        stbl_payload.extend_from_slice(&build_stsz(&[12]));
        stbl_payload.extend_from_slice(&build_chunk_offsets(999_999, false));
        let minf = mov_box(b"minf", &mov_box(b"stbl", &stbl_payload));
        let mut mdia_payload = build_mdhd(30_000, 1000);
        mdia_payload.extend_from_slice(&build_hdlr(b"vide"));
        mdia_payload.extend_from_slice(&minf);
        let trak = mov_box(b"trak", &mov_box(b"mdia", &mdia_payload));
        let mut moov_payload = build_mvhd(30_000, 1000);
        moov_payload.extend_from_slice(&trak);
        push(
            "sample-hors-fichier",
            [ftyp, mov_box(b"moov", &moov_payload)].concat(),
            MovExpected::Error(DemuxError::SampleOutOfBounds),
        );
    }
    {
        // Deux boîtes moov
        let base =
            build_synth_mov(&SynthMovSpec { frame_count: 1, simple_edts_media_time: None, ..SynthMovSpec::default() });
        let mut dup = base;
        dup.extend_from_slice(&mov_box(b"moov", &build_mvhd(30_000, 1000)));
        push("double-moov", dup, MovExpected::Error(DemuxError::DuplicateBox));
    }

    // 20-39 : 20 troncatures systématiques du fichier de référence court (toutes dans moov/mdat)
    let small_valid = build_synth_mov(&SynthMovSpec {
        frame_count: 6,
        moov_at_end: false,
        simple_edts_media_time: Some(1000),
        ..SynthMovSpec::default()
    });
    for (idx, frac) in [
        8usize,
        12,
        16,
        20,
        24,
        32,
        48,
        64,
        80,
        100,
        120,
        150,
        180,
        210,
        240,
        270,
        300,
        320,
        small_valid.len().saturating_sub(24),
        small_valid.len().saturating_sub(5),
    ]
    .into_iter()
    .enumerate()
    {
        let cut = frac.min(small_valid.len().saturating_sub(1));
        push(&format!("tronque-{idx:02}"), small_valid[..cut].to_vec(), MovExpected::AnyError);
    }

    // 40-49 : tables incohérentes (stts, ctts, stsc, identifiant stsd)
    for (name, bytes) in inconsistent_table_mov_cases() {
        push(name, bytes, MovExpected::Error(DemuxError::IncompleteSampleTable));
    }

    // 50-53 : échantillons hors charge utile d'un mdat
    for (name, bytes) in out_of_mdat_mov_cases() {
        push(name, bytes, MovExpected::Error(DemuxError::SampleOutOfBounds));
    }

    // 54-59 : 6 corruptions structurelles déterministes de tailles de boîtes dans moov -> total 59 cas >= 50
    let ftyp_len = ftyp_mov().len();
    for (idx, bad_size) in [0u32, 2, 7, 9, 0x00FF_FFFF, u32::MAX].into_iter().enumerate() {
        let mut mutated = small_valid.clone();
        mutated[ftyp_len..ftyp_len + 4].copy_from_slice(&bad_size.to_be_bytes());
        push(&format!("taille-moov-corrompue-{idx:02}"), mutated, MovExpected::AnyError);
    }

    out
}
