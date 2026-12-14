//! Corpus déterministe de fichiers MOV synthétiques et mutés (sous-lot F.2b, >= 50 cas).
//!
//! Généré entièrement par du code (aucune donnée personnelle ni média réel, noms `ZZ-TEST-*`).
//! Compilé uniquement avec la fonctionnalité `corpus`.

use crate::corpus::Rng;
use crate::demux_mov::DemuxError;
use crate::limits::{
    MAX_BOX_DEPTH, MAX_CODEC_PRIVATE_BYTES, MAX_DEMUX_MOOV_BYTES, MAX_INDEX_ENTRIES, MAX_PACKET_BYTES,
};
use utsushi_ipc::limits::MAX_TRACKS;

/// Résultat attendu du démultiplexeur MOV sur un échantillon du corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovExpected {
    /// Erreur exacte attendue.
    Error(DemuxError),
    /// Une erreur typée quelconque (`CorruptMedia`, `LimitExceeded` ou `UnsupportedFormat`).
    AnyError,
    /// Aucune panique ni blocage (mutation pseudo-aléatoire).
    NoPanic,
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
            // Motif I/P/B/B (ordre DTS : 0, +3, +1, +1 -> PTS 2, 5, 3, 4 ; puis +2, +3, +1, +1...)
            // Motif simple de 3 images : [2000, 0, -1000] en ctts v1 ou [2000, 1000, 0] en ctts v0.
            ctts_pattern: vec![2_000, 0, 1_000],
            ctts_version: 0,
            keyframe_interval: 60,
            moov_at_end: true,
            use_co64: false,
            simple_edts_media_time: Some(2_000),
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

fn build_mdhd(timescale: u32, duration: u32) -> Vec<u8> {
    let mut body = vec![0u8; 20];
    body[8..12].copy_from_slice(&timescale.to_be_bytes());
    body[12..16].copy_from_slice(&duration.to_be_bytes());
    full_box(b"mdhd", 0, [0, 0, 0], &body)
}

fn build_hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![0u8; 21];
    body[4..8].copy_from_slice(handler);
    full_box(b"hdlr", 0, [0, 0, 0], &body)
}

fn build_stsd(spec: &SynthMovSpec) -> Vec<u8> {
    let mut visual = vec![0u8; 78];
    visual[24..26].copy_from_slice(&spec.width.to_be_bytes());
    visual[26..28].copy_from_slice(&spec.height.to_be_bytes());
    let cfg = mov_box(&spec.config_fourcc, &spec.config_bytes);
    visual.extend_from_slice(&cfg);
    let entry = mov_box(&spec.codec_fourcc, &visual);

    let mut body = Vec::with_capacity(4 + entry.len());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&entry);
    full_box(b"stsd", 0, [0, 0, 0], &body)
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

fn build_stss(frame_count: u32, interval: u32) -> Vec<u8> {
    let step = interval.max(1);
    let mut indices = Vec::new();
    let mut idx = 1u32;
    while idx <= frame_count {
        indices.push(idx);
        idx = idx.saturating_add(step);
    }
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

/// Construit un fichier MOV synthétique complet avec données d'échantillons identifiables.
pub fn build_synth_mov(spec: &SynthMovSpec) -> Vec<u8> {
    let mut mdat_payload = Vec::new();
    let mut sample_sizes = Vec::with_capacity(spec.frame_count as usize);
    for i in 0..spec.frame_count {
        // Chaque échantillon est un faux NALU length-prefixed de 12 octets contenant son index.
        let mut pkt = Vec::with_capacity(12);
        pkt.extend_from_slice(&8u32.to_be_bytes());
        pkt.extend_from_slice(b"PKT!");
        pkt.extend_from_slice(&i.to_be_bytes());
        sample_sizes.push(pkt.len() as u32);
        mdat_payload.extend_from_slice(&pkt);
    }

    let ftyp = ftyp_mov();
    let mdat = mov_box(b"mdat", &mdat_payload);

    let make_moov = |mdat_data_offset: u64| -> Vec<u8> {
        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&build_stsd(spec));
        stbl_payload.extend_from_slice(&build_stts(spec.frame_count, spec.frame_delta));
        if !spec.ctts_pattern.is_empty() {
            stbl_payload.extend_from_slice(&build_ctts(spec.frame_count, &spec.ctts_pattern, spec.ctts_version));
        }
        stbl_payload.extend_from_slice(&build_stss(spec.frame_count, spec.keyframe_interval));
        stbl_payload.extend_from_slice(&build_stsc(spec.frame_count));
        stbl_payload.extend_from_slice(&build_stsz(&sample_sizes));
        stbl_payload.extend_from_slice(&build_chunk_offsets(mdat_data_offset, spec.use_co64));
        let stbl = mov_box(b"stbl", &stbl_payload);
        let minf = mov_box(b"minf", &stbl);

        let total_ticks = spec.frame_count.saturating_mul(spec.frame_delta);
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
        ctts_pattern: vec![2_000, -1_000, 0],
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

/// Retourne un corpus déterministe d'au moins 50 fichiers MOV synthétiques mutés (CF2b-3).
pub fn mov_samples() -> Vec<MovSample> {
    let mut out = Vec::with_capacity(64);
    let mut push = |name: &str, bytes: Vec<u8>, expected: MovExpected| {
        out.push(MovSample { name: format!("ZZ-TEST-mov-{name}"), bytes, expected });
    };

    // 1-4 : en-têtes absents ou tronqués
    push("vide", Vec::new(), MovExpected::Error(DemuxError::Truncated));
    push("trop-court-4", b"ftyp".to_vec(), MovExpected::Error(DemuxError::Truncated));
    push("pas-isobmff", b"RIFF\x00\x00\x00\x00AVI ".to_vec(), MovExpected::Error(DemuxError::NotIsoBmff));
    push("sans-moov", ftyp_mov(), MovExpected::Error(DemuxError::MissingMoov));

    // 5-7 : MOV fragmenté et edts complexes (CF2b-2)
    push("frag-moof", fragmented_mov_moof(), MovExpected::Error(DemuxError::FragmentedMov));
    push("frag-mvex", fragmented_mov_mvex(), MovExpected::Error(DemuxError::FragmentedMov));
    push("edts-multi", edts_multi_segment_mov(), MovExpected::Error(DemuxError::UnsupportedEditList));
    push("edts-cadence", edts_rate_change_mov(), MovExpected::Error(DemuxError::UnsupportedEditList));
    push("codec-prores", unsupported_codec_mov(), MovExpected::Error(DemuxError::UnsupportedCodec));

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

    // 27-36 : troncatures systématiques du fichier de référence court
    let small_valid = build_synth_mov(&SynthMovSpec {
        frame_count: 6,
        moov_at_end: false,
        simple_edts_media_time: Some(1000),
        ..SynthMovSpec::default()
    });
    for (idx, frac) in
        [8usize, 16, 24, 48, 80, 120, 180, 240, 320, small_valid.len().saturating_sub(5)].into_iter().enumerate()
    {
        let cut = frac.min(small_valid.len().saturating_sub(1));
        push(&format!("tronque-{idx}"), small_valid[..cut].to_vec(), MovExpected::AnyError);
    }

    // 37-60 : 24 mutations pseudo-aléatoires déterministes (graine fixe) -> total 60 cas >= 50 !
    let mut rng = Rng::new(0xF2B0_2026_1214_0001);
    for idx in 0..24 {
        let mut mutated = small_valid.clone();
        let flips = 1 + rng.below(6);
        for _ in 0..flips {
            let pos = rng.below(mutated.len());
            mutated[pos] ^= 1u8 << (rng.below(8));
        }
        push(&format!("mute-{idx:02}"), mutated, MovExpected::NoPanic);
    }

    out
}
