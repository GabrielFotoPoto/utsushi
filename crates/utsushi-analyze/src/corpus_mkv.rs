//! Générateur déterministe de fichiers MKV synthétiques et corpus de régression muté (CF2c-1 à CF2c-4).
//!
//! Tous les noms sont fictifs (`ZZ-TEST-*`). Utilisé par les tests d'intégration et par `utsushi-fuzz`.

use crate::demux::DemuxError;
use crate::limits::{
    MAX_CODEC_PRIVATE_BYTES, MAX_DEMUX_STEP_ELEMENTS, MAX_EBML_HEADER_SIZE, MAX_HEADER_STRIP_BYTES, MAX_INDEX_BYTES,
    MAX_INDEX_ENTRIES, MAX_SEEKHEAD_ENTRIES, MAX_VIDEO_PACKET_BYTES,
};

/// Échantillon muté du corpus MKV.
pub struct MkvSample {
    pub name: &'static str,
    pub bytes: Vec<u8>,
    pub expected: MkvExpected,
}

/// Résultat attendu pour un échantillon du corpus MKV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MkvExpected {
    /// Erreur précise attendue à l'ouverture ou à la lecture.
    Error(DemuxError),
    /// Toute erreur typée est acceptée (par exemple selon l'ordre de détection).
    AnyError,
}

// --- Utilitaires d'encodage EBML (synthèse uniquement) ----------------------------------------------

/// Encode un entier non signé en VINT de taille EBML (1 à 8 octets).
pub fn ebml_size(size: u64) -> Vec<u8> {
    if size < 0x7F {
        vec![(size as u8) | 0x80]
    } else if size < 0x3FFF {
        let v = size | 0x4000;
        v.to_be_bytes()[6..8].to_vec()
    } else if size < 0x1F_FFFF {
        let v = size | 0x20_0000;
        v.to_be_bytes()[5..8].to_vec()
    } else if size < 0x0FFF_FFFF {
        let v = size | 0x1000_0000;
        v.to_be_bytes()[4..8].to_vec()
    } else {
        let v = size | 0x0100_0000_0000_0000;
        v.to_be_bytes().to_vec()
    }
}

/// Encode un identifiant EBML brut (1 à 4 octets).
pub fn ebml_id(id: u32) -> Vec<u8> {
    if id <= 0xFF {
        vec![id as u8]
    } else if id <= 0xFFFF {
        (id as u16).to_be_bytes().to_vec()
    } else if id <= 0xFF_FFFF {
        id.to_be_bytes()[1..4].to_vec()
    } else {
        id.to_be_bytes().to_vec()
    }
}

/// Construit un élément EBML complet `[id][size][payload]`.
pub fn ebml_elem(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = ebml_id(id);
    out.extend_from_slice(&ebml_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

/// Construit un élément EBML avec une taille falsifiée (sans allouer le payload annoncé).
pub fn ebml_elem_declared_size(id: u32, declared_size: u64, actual_payload: &[u8]) -> Vec<u8> {
    let mut out = ebml_id(id);
    out.extend_from_slice(&ebml_size(declared_size));
    out.extend_from_slice(actual_payload);
    out
}

/// Encode un entier non signé EBML en longueur minimale (1 à 8 octets).
pub fn ebml_uint(id: u32, val: u64) -> Vec<u8> {
    let bytes = val.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    ebml_elem(id, &bytes[first_nz..])
}

/// Encode un flottant 64 bits EBML.
pub fn ebml_f64(id: u32, val: f64) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

/// Construit un en-tête EBML valide avec le `DocType` indiqué.
pub fn ebml_header(doctype: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0x4286, 1)); // EBMLVersion
    body.extend_from_slice(&ebml_uint(0x42F7, 1)); // EBMLReadVersion
    body.extend_from_slice(&ebml_uint(0x42F2, 4)); // EBMLMaxIDLength
    body.extend_from_slice(&ebml_uint(0x42F3, 8)); // EBMLMaxSizeLength
    body.extend_from_slice(&ebml_elem(0x4282, doctype.as_bytes())); // DocType
    body.extend_from_slice(&ebml_uint(0x4287, 4)); // DocTypeVersion
    body.extend_from_slice(&ebml_uint(0x4285, 2)); // DocTypeReadVersion
    ebml_elem(0x1A45_DFA3, &body)
}

/// Construit un `SimpleBlock` (ou `Block`) pour une piste (1..126), un décalage signé et des drapeaux.
pub fn make_block_payload(track_num: u64, rel_ts: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut out = ebml_size(track_num);
    out.extend_from_slice(&rel_ts.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(data);
    out
}

/// Construit un élément `Info` standard (`TimestampScale` = 1 ms, durée = `duration_ms`).
pub fn make_info(timestamp_scale: u64, duration_ms: f64) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0x2A_D7B1, timestamp_scale));
    body.extend_from_slice(&ebml_f64(0x4489, duration_ms));
    ebml_elem(0x1549_A966, &body)
}

/// Options d'une piste vidéo synthétique.
pub struct SynthVideoTrack<'a> {
    pub track_num: u64,
    pub codec_id: &'a str,
    pub codec_private: &'a [u8],
    pub width: u64,
    pub height: u64,
    pub content_encodings: Option<Vec<u8>>,
}

/// Construit un élément `TrackEntry` vidéo.
pub fn make_video_track_entry(spec: &SynthVideoTrack<'_>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0xD7, spec.track_num));
    body.extend_from_slice(&ebml_uint(0x83, 1)); // TrackType = video
    body.extend_from_slice(&ebml_elem(0x86, spec.codec_id.as_bytes()));
    if !spec.codec_private.is_empty() {
        body.extend_from_slice(&ebml_elem(0x63A2, spec.codec_private));
    }
    let mut video = Vec::new();
    video.extend_from_slice(&ebml_uint(0xB0, spec.width));
    video.extend_from_slice(&ebml_uint(0xBA, spec.height));
    body.extend_from_slice(&ebml_elem(0xE0, &video));
    if let Some(enc) = &spec.content_encodings {
        body.extend_from_slice(enc);
    }
    ebml_elem(0xAE, &body)
}

/// Options d'une piste audio synthétique ; un champ à `None` n'est pas écrit.
pub struct SynthAudioTrack<'a> {
    pub track_num: u64,
    pub codec_id: &'a str,
    pub language: Option<&'a [u8]>,
    pub name: Option<&'a [u8]>,
    pub flag_default: Option<u64>,
    pub channels: Option<u64>,
    pub sampling_frequency: Option<f64>,
}

/// Construit un élément `TrackEntry` audio.
pub fn make_audio_track_entry(spec: &SynthAudioTrack<'_>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0xD7, spec.track_num));
    body.extend_from_slice(&ebml_uint(0x83, 2)); // TrackType = audio
    body.extend_from_slice(&ebml_elem(0x86, spec.codec_id.as_bytes()));
    if let Some(language) = spec.language {
        body.extend_from_slice(&ebml_elem(0x22_B59C, language));
    }
    if let Some(name) = spec.name {
        body.extend_from_slice(&ebml_elem(0x536E, name));
    }
    if let Some(flag) = spec.flag_default {
        body.extend_from_slice(&ebml_uint(0x88, flag));
    }
    let mut audio = Vec::new();
    if let Some(frequency) = spec.sampling_frequency {
        audio.extend_from_slice(&ebml_f64(0xB5, frequency));
    }
    if let Some(channels) = spec.channels {
        audio.extend_from_slice(&ebml_uint(0x9F, channels));
    }
    body.extend_from_slice(&ebml_elem(0xE1, &audio));
    ebml_elem(0xAE, &body)
}

/// Options d'une piste de sous-titres synthétique ; un champ à `None` n'est pas écrit. `raw_flags` reçoit des éléments déjà
/// encodés (drapeau vide, répété, hors bornes) pour les essais hostiles.
pub struct SynthSubtitleTrack<'a> {
    pub track_num: u64,
    pub codec_id: &'a str,
    pub language: Option<&'a [u8]>,
    pub name: Option<&'a [u8]>,
    pub flag_default: Option<u64>,
    pub flag_forced: Option<u64>,
    pub flag_hearing_impaired: Option<u64>,
    pub raw_flags: Vec<u8>,
}

/// Construit un élément `TrackEntry` de sous-titres (`TrackType` 17).
pub fn make_subtitle_track_entry(spec: &SynthSubtitleTrack<'_>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0xD7, spec.track_num));
    body.extend_from_slice(&ebml_uint(0x83, 17));
    body.extend_from_slice(&ebml_elem(0x86, spec.codec_id.as_bytes()));
    if let Some(language) = spec.language {
        body.extend_from_slice(&ebml_elem(0x22_B59C, language));
    }
    if let Some(name) = spec.name {
        body.extend_from_slice(&ebml_elem(0x536E, name));
    }
    for (id, flag) in [(0x88, spec.flag_default), (0x55AA, spec.flag_forced), (0x55AB, spec.flag_hearing_impaired)] {
        if let Some(flag) = flag {
            body.extend_from_slice(&ebml_uint(id, flag));
        }
    }
    body.extend_from_slice(&spec.raw_flags);
    ebml_elem(0xAE, &body)
}

/// Construit un `ContentEncodings` avec un seul `ContentEncoding` (`header stripping`).
pub fn make_header_strip_encoding(prefix: &[u8]) -> Vec<u8> {
    let mut comp = Vec::new();
    comp.extend_from_slice(&ebml_uint(0x4254, 3)); // ContentCompAlgo = 3 (header stripping)
    comp.extend_from_slice(&ebml_elem(0x4255, prefix));
    let mut enc = Vec::new();
    enc.extend_from_slice(&ebml_uint(0x5032, 1)); // Scope = frame contents
    enc.extend_from_slice(&ebml_uint(0x5033, 0)); // Type = compression
    enc.extend_from_slice(&ebml_elem(0x5034, &comp));
    ebml_elem(0x6D80, &ebml_elem(0x6240, &enc))
}

/// Construit un `Segment` complet avec `SeekHead`, `Info`, `Tracks`, `Clusters` (avec B-frames) et `Cues` en fin.
///
/// Produit 4 clusters à 0 s, 2 s, 4 s, 6 s (total 8 s), chacun contenant une image clé + 2 images non clés
/// (avec réordonnancement B-frame : PTS 0, 66 ms, 33 ms, etc., ou `BlockGroup` sur le dernier cluster).
pub fn build_reference_mkv(
    codec_id: &str,
    codec_private: &[u8],
    header_strip: Option<&[u8]>,
    extra_tracks: &[Vec<u8>],
    attachments: Option<&[u8]>,
) -> Vec<u8> {
    let info = make_info(1_000_000, 8_000.0);

    let mut tracks_body = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id,
        codec_private,
        width: 1920,
        height: 1080,
        content_encodings: header_strip.map(make_header_strip_encoding),
    });
    for t in extra_tracks {
        tracks_body.extend_from_slice(t);
    }
    let tracks = ebml_elem(0x1654_AE6B, &tracks_body);

    // Construit 4 clusters : t = 0 ms, 2000 ms, 4000 ms, 6000 ms.
    // Chaque cluster a 3 images (I, P, B) pour exercer les PTS non monotones en ordre de décodage
    // et un BlockGroup dans le cluster à 4000 ms.
    let cluster_times_ms: [u64; 4] = [0, 2_000, 4_000, 6_000];
    let mut clusters = Vec::new();
    for (ci, &t_ms) in cluster_times_ms.iter().enumerate() {
        let mut cbody = Vec::new();
        cbody.extend_from_slice(&ebml_uint(0xE7, t_ms));
        // Trame 0 : image clé à +0 ms
        let p0 = [0x65, ci as u8, 0x00, 0xAA];
        cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &p0)));
        // Trame 1 : P-frame à +1000 ms (reçue avant la B-frame)
        let p1 = [0x41, ci as u8, 0x01, 0xBB];
        if ci == 2 {
            // Utilise BlockGroup avec ReferenceBlock (non keyframe) sur le cluster 4 s.
            let mut bg = Vec::new();
            bg.extend_from_slice(&ebml_elem(0xA1, &make_block_payload(1, 1000, 0x00, &p1)));
            bg.extend_from_slice(&ebml_elem(0xFB, &(-1000i16).to_be_bytes()));
            cbody.extend_from_slice(&ebml_elem(0xA0, &bg));
        } else {
            cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 1000, 0x00, &p1)));
        }
        // Trame 2 : B-frame à +500 ms (entre 0 et 1000 ms)
        let p2 = [0x01, ci as u8, 0x02, 0xCC];
        cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 500, 0x00, &p2)));
        clusters.push(ebml_elem(0x1F43_B675, &cbody));
    }

    // Calcule les positions relatives au début du payload de Segment.
    // On réserve d'abord un Void de taille fixe pour le SeekHead afin de connaître exactement les offsets.
    let seekhead_placeholder_len = 128usize;
    let info_pos = seekhead_placeholder_len as u64;
    let tracks_pos = info_pos + info.len() as u64;
    let mut cursor = tracks_pos + tracks.len() as u64;

    let attach_elem = attachments.map(|raw| ebml_elem(0x1941_A469, raw));
    if let Some(att) = &attach_elem {
        cursor += att.len() as u64;
    }

    let mut cluster_positions = Vec::new();
    for c in &clusters {
        cluster_positions.push(cursor);
        cursor += c.len() as u64;
    }
    let cues_pos = cursor;

    // Construit Cues (4 CuePoints, un par cluster).
    let mut cues_body = Vec::new();
    for (&t_ms, &c_pos) in cluster_times_ms.iter().zip(&cluster_positions) {
        let mut tp = Vec::new();
        tp.extend_from_slice(&ebml_uint(0xF7, 1));
        tp.extend_from_slice(&ebml_uint(0xF1, c_pos));
        let mut cp = Vec::new();
        cp.extend_from_slice(&ebml_uint(0xB3, t_ms));
        cp.extend_from_slice(&ebml_elem(0xB7, &tp));
        cues_body.extend_from_slice(&ebml_elem(0xBB, &cp));
    }
    let cues = ebml_elem(0x1C53_BB6B, &cues_body);

    // Construit SeekHead pointant vers Info, Tracks et Cues, complété par Void jusqu'à seekhead_placeholder_len.
    let mut sh_body = Vec::new();
    for (id, pos) in [(0x1549_A966u32, info_pos), (0x1654_AE6Bu32, tracks_pos), (0x1C53_BB6Bu32, cues_pos)] {
        let mut entry = Vec::new();
        entry.extend_from_slice(&ebml_elem(0x53AB, &id.to_be_bytes()));
        entry.extend_from_slice(&ebml_uint(0x53AC, pos));
        sh_body.extend_from_slice(&ebml_elem(0x4DBB, &entry));
    }
    let mut seekhead = ebml_elem(0x114D_9B74, &sh_body);
    assert!(seekhead.len() + 2 <= seekhead_placeholder_len);
    let pad_len = seekhead_placeholder_len - seekhead.len() - 2;
    seekhead.push(0xEC); // Void
    seekhead.push((pad_len as u8) | 0x80);
    seekhead.resize(seekhead_placeholder_len, 0);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&seekhead);
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    if let Some(att) = &attach_elem {
        seg_body.extend_from_slice(att);
    }
    for c in &clusters {
        seg_body.extend_from_slice(c);
    }
    seg_body.extend_from_slice(&cues);

    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

/// `avcC` fictif d'un H.264 High 8 bits en 4:2:0 : un vrai SPS (que la sonde lit), un PPS minimal.
pub fn avcc_high_8_bit() -> Vec<u8> {
    let sps: [u8; 27] = [
        0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04,
        0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58,
    ];
    let mut avcc = vec![0x01, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, sps.len() as u8];
    avcc.extend_from_slice(&sps);
    avcc.extend_from_slice(&[0x01, 0x00, 0x02, 0x68, 0xEE]);
    avcc
}

/// `avcC` fictif dont le SPS annonce `profile_idc`, `chroma_format_idc` et les profondeurs de bits (moins 8) :
/// de quoi fabriquer des H.264 High 10 ou 4:2:2 sans média réel. Les profils sans champs de chrominance les ignorent.
pub fn avcc_synthetic(profile_idc: u8, chroma_format_idc: u32, luma_minus8: u32, chroma_minus8: u32) -> Vec<u8> {
    let mut bits: Vec<bool> = Vec::new();
    let mut put = |value: u32, count: u32| (0..count).rev().for_each(|i| bits.push((value >> i) & 1 == 1));
    let put_ue = |put: &mut dyn FnMut(u32, u32), value: u32| {
        let v = value + 1;
        let len = 32 - v.leading_zeros();
        put(0, len - 1);
        put(v, len);
    };
    put(u32::from(profile_idc), 8);
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        put(0x0028, 16);
        put_ue(&mut put, 0);
        put_ue(&mut put, chroma_format_idc);
        if chroma_format_idc == 3 {
            put(0, 1);
        }
        put_ue(&mut put, luma_minus8);
        put_ue(&mut put, chroma_minus8);
        put_ue(&mut put, 4);
    }
    put(1, 1);
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut sps = vec![0x67];
    sps.extend(bits.chunks(8).map(|c| c.iter().fold(0u8, |acc, b| (acc << 1) | u8::from(*b))));
    let mut avcc = vec![0x01, profile_idc, 0x00, 0x28, 0xFF, 0xE1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(&sps);
    avcc.extend_from_slice(&[0x01, 0x00, 0x02, 0x68, 0xEE]);
    avcc
}

/// `avcC` fictif à deux SPS : le premier décrit `first`, le second `second` (mêmes paramètres que
/// [`avcc_synthetic`]). Le décodeur reçoit tous les SPS, la sonde et l'analyse de `avcC` doivent donc tous les contrôler.
pub fn avcc_two_sps(first: (u8, u32, u32, u32), second: (u8, u32, u32, u32)) -> Vec<u8> {
    let sps_of = |(profile, chroma, luma, chroma_depth): (u8, u32, u32, u32)| {
        let avcc = avcc_synthetic(profile, chroma, luma, chroma_depth);
        let len = usize::from(u16::from_be_bytes([avcc[6], avcc[7]]));
        avcc[8..8 + len].to_vec()
    };
    let (a, b) = (sps_of(first), sps_of(second));
    let mut avcc = vec![0x01, first.0, 0x00, 0x28, 0xFF, 0xE2];
    for sps in [&a, &b] {
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(sps);
    }
    avcc.extend_from_slice(&[0x01, 0x00, 0x02, 0x68, 0xEE]);
    avcc
}

/// `hvcC` fictif dont l'en-tête annonce `chroma_format_idc` et les profondeurs de bits (moins 8), sans tableaux de
/// paramètres : de quoi fabriquer des HEVC 8 bits, Main 10 ou 4:2:2 sans média réel.
pub fn hvcc_synthetic(chroma_format_idc: u8, bit_depth_luma_minus8: u8, bit_depth_chroma_minus8: u8) -> Vec<u8> {
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1; // configurationVersion
    hvcc[1] = 0x01; // general_profile_space=0, tier=0, profile_idc=1
    hvcc[2] = 0x60; // general_profile_compatibility_flags
    hvcc[6] = 0x90; // general_constraint_indicator_flags
    hvcc[12] = 0x5D; // general_level_idc
    hvcc[13] = 0xF0; // reserved + min_spatial_segmentation_idc
    hvcc[15] = 0xFC; // reserved + parallelismType=0
    hvcc[16] = 0xFC | (chroma_format_idc & 0x03);
    hvcc[17] = 0xF8 | (bit_depth_luma_minus8 & 0x07);
    hvcc[18] = 0xF8 | (bit_depth_chroma_minus8 & 0x07);
    hvcc[21] = 0x0F; // temporalIdNested=1, lengthSizeMinusOne=3 (4 octets)
    hvcc[22] = 0; // numOfArrays
    hvcc
}

/// Construit un bloc EBML `Chapters` (0x1043A770) contenant une `EditionEntry` plate.
pub fn chapters_element(chapters: &[(u64, &[u8])]) -> Vec<u8> {
    let mut edition = Vec::new();
    for &(start_ms, title) in chapters {
        let mut atom = Vec::new();
        atom.extend_from_slice(&ebml_uint(0x91, start_ms.saturating_mul(1_000_000)));
        if !title.is_empty() {
            let display = ebml_elem(0x80, &ebml_elem(0x85, title));
            atom.extend_from_slice(&display);
        }
        edition.extend_from_slice(&ebml_elem(0xB6, &atom));
    }
    ebml_elem(0x1043_A770, &ebml_elem(0x45B9, &edition))
}

/// Fichier de référence `ZZ-TEST-chapitres.mkv` en H.264 avec 3 chapitres (0 s, 30 s, 60 s, durée 90 s).
pub fn reference_mkv_with_chapters() -> Vec<u8> {
    let ch = chapters_element(&[(0, b"Intro"), (30_000, b"Acte 1"), (60_000, b"Final")]);
    build_mkv_with_chapters(90_000.0, &ch, false)
}

/// Construit un MKV minimal H.264 de durée `duration_ms` avec un bloc `Chapters` avant ou après `Cluster`.
pub fn build_mkv_with_chapters(duration_ms: f64, chapters: &[u8], after_cluster: bool) -> Vec<u8> {
    let info = ebml_elem(0x1549_A966, &[ebml_uint(0x2A_D7B1, 1_000_000), ebml_f64(0x4489, duration_ms)].concat());
    let video = ebml_elem(0xE0, &[ebml_uint(0xB0, 1280), ebml_uint(0xBA, 720)].concat());
    let track_entry = ebml_elem(
        0xAE,
        &[
            ebml_uint(0xD7, 1),
            ebml_uint(0x83, 1),
            ebml_elem(0x86, b"V_MPEG4/ISO/AVC"),
            ebml_elem(0x63A2, &avcc_high_8_bit()),
            video,
        ]
        .concat(),
    );
    let tracks = ebml_elem(0x1654_AE6B, &track_entry);
    let mut sb = vec![0x81, 0x00, 0x00, 0x80];
    sb.extend_from_slice(&[0x00, 0x00, 0x00, 0x02, 0x65, 0x88]);
    let cluster = ebml_elem(0x1F43_B675, &[ebml_uint(0xE7, 0), ebml_elem(0xA3, &sb)].concat());

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    if !after_cluster {
        seg_body.extend_from_slice(chapters);
    }
    seg_body.extend_from_slice(&cluster);
    if after_cluster {
        seg_body.extend_from_slice(chapters);
    }

    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

/// Fichier de référence `ZZ-TEST-1080p.mkv` en H.264.
pub fn reference_mkv_h264() -> Vec<u8> {
    build_reference_mkv("V_MPEG4/ISO/AVC", &avcc_high_8_bit(), None, &[], None)
}

/// Fichier de référence `ZZ-TEST-1080p-hevc.mkv` en HEVC.
pub fn reference_mkv_hevc() -> Vec<u8> {
    build_reference_mkv("V_MPEGH/ISO/HEVC", &hvcc_synthetic(1, 0, 0), None, &[], None)
}

/// Fichier de référence avec `header stripping` de 4 octets (`00 00 00 01`).
pub fn reference_mkv_header_strip() -> Vec<u8> {
    let avcc = avcc_high_8_bit();
    build_reference_mkv("V_MPEG4/ISO/AVC", &avcc, Some(&[0x00, 0x00, 0x00, 0x01]), &[], None)
}

/// Fichier de référence avec pièces jointes (`Attachments`, police factice) et piste sous-titres ASS (CF2c-3).
/// Renvoie `(octets_mkv, plage_corps_attachments)`.
pub fn reference_mkv_with_attachments_and_ass() -> (Vec<u8>, std::ops::Range<u64>) {
    let avcc = avcc_high_8_bit();
    // Piste sous-titres ASS (track 2)
    let mut ass_body = Vec::new();
    ass_body.extend_from_slice(&ebml_uint(0xD7, 2));
    ass_body.extend_from_slice(&ebml_uint(0x83, 17)); // TrackType = subtitle
    ass_body.extend_from_slice(&ebml_elem(0x86, b"S_TEXT/ASS"));
    let ass_track = ebml_elem(0xAE, &ass_body);

    // Pièce jointe factice de 4096 octets (motif reconnaissable, jamais lu en mémoire).
    let fake_font = vec![0xF0u8; 4096];
    let mut attached_file = Vec::new();
    attached_file.extend_from_slice(&ebml_elem(0x466E, b"ZZ-TEST-police.ttf"));
    attached_file.extend_from_slice(&ebml_elem(0x4660, b"application/x-truetype-font"));
    attached_file.extend_from_slice(&ebml_elem(0x465C, &fake_font));
    let raw_attachments = ebml_elem(0x61A7, &attached_file);

    let mkv = build_reference_mkv("V_MPEG4/ISO/AVC", &avcc, None, &[ass_track], Some(&raw_attachments));

    // Localise exactement la plage du corps de l'élément `Attachments` (0x1941A469) pour prouver qu'il n'est jamais lu.
    let marker = [0x19u8, 0x41, 0xA4, 0x69];
    let pos = mkv.windows(4).position(|w| w == marker).expect("Attachments absent");
    // Après les 4 octets d'ID, on saute la taille VINT pour trouver le début du corps.
    let first_sz = mkv[pos + 4];
    let vint_len = first_sz.leading_zeros() as usize + 1;
    let body_start = (pos + 4 + vint_len) as u64;
    let body_end = body_start + raw_attachments.len() as u64;
    (mkv, body_start..body_end)
}

/// Construit un MKV minimal avec `Tracks` et `Cluster` personnalisés.
fn minimal_mkv(tracks: &[u8], cluster: &[u8]) -> Vec<u8> {
    let mut seg = Vec::new();
    seg.extend_from_slice(&make_info(1_000_000, 1_000.0));
    seg.extend_from_slice(tracks);
    seg.extend_from_slice(cluster);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    out
}

fn default_cluster() -> Vec<u8> {
    let mut c = ebml_uint(0xE7, 0);
    c.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01, 0x02])));
    ebml_elem(0x1F43_B675, &c)
}

fn default_tracks_with_encoding(enc: Vec<u8>) -> Vec<u8> {
    let entry = make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &[0x01, 0x64, 0x00, 0x28],
        width: 1280,
        height: 720,
        content_encodings: Some(enc),
    });
    ebml_elem(0x1654_AE6B, &entry)
}

fn wrap_nested_masters(depth: usize) -> Vec<u8> {
    let mut inner = ebml_elem(0xEC, &[0x00]); // Void au fond
    for _ in 0..depth {
        inner = ebml_elem(0x1853_8067, &inner); // Segment imbriqué
    }
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&inner);
    out
}

/// Corpus déterministe d'au moins 50 fichiers MKV synthétiques mutés (CF2c-2 et CF2c-4).
pub fn mkv_samples() -> Vec<MkvSample> {
    let mut out = Vec::new();
    let ref_mkv = reference_mkv_h264();

    // 1-8 : En-tête EBML et DocType
    out.push(MkvSample {
        name: "ZZ-TEST-vide.mkv",
        bytes: Vec::new(),
        expected: MkvExpected::Error(DemuxError::Truncated),
    });
    out.push(MkvSample {
        name: "ZZ-TEST-trop-court.mkv",
        bytes: vec![0x1A, 0x45, 0xDF],
        expected: MkvExpected::Error(DemuxError::Truncated),
    });
    out.push(MkvSample {
        name: "ZZ-TEST-pas-ebml.mkv",
        bytes: b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isommp41".to_vec(),
        expected: MkvExpected::Error(DemuxError::UnsupportedContainer),
    });
    {
        let mut b = ebml_header("webm");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &[]));
        out.push(MkvSample {
            name: "ZZ-TEST-doctype-webm.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::UnsupportedContainer),
        });
    }
    {
        let mut b = ebml_header("zztest");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &[]));
        out.push(MkvSample {
            name: "ZZ-TEST-doctype-inconnu.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::UnsupportedContainer),
        });
    }
    {
        let hdr = ebml_elem(0x1A45_DFA3, &ebml_uint(0x4286, 1));
        out.push(MkvSample {
            name: "ZZ-TEST-doctype-absent.mkv",
            bytes: hdr,
            expected: MkvExpected::Error(DemuxError::UnsupportedContainer),
        });
    }
    out.push(MkvSample {
        name: "ZZ-TEST-ebml-header-geant.mkv",
        bytes: ebml_elem_declared_size(0x1A45_DFA3, MAX_EBML_HEADER_SIZE + 1, &[0x42, 0x86, 0x81, 0x01]),
        expected: MkvExpected::Error(DemuxError::LimitExceeded),
    });
    out.push(MkvSample {
        name: "ZZ-TEST-sans-segment.mkv",
        bytes: ebml_header("matroska"),
        expected: MkvExpected::Error(DemuxError::Truncated),
    });

    // 9-18 : Segment, pistes, codecs, dimensions, timescale
    {
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &[]));
        out.push(MkvSample {
            name: "ZZ-TEST-segment-vide.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::NoVideoTrack),
        });
    }
    {
        let mut seg = make_info(1_000_000, 1_000.0);
        seg.extend_from_slice(&default_cluster());
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
        out.push(MkvSample {
            name: "ZZ-TEST-sans-tracks.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::NoVideoTrack),
        });
    }
    {
        let mut te = ebml_uint(0xD7, 1);
        te.extend_from_slice(&ebml_uint(0x83, 2)); // audio
        te.extend_from_slice(&ebml_elem(0x86, b"A_OPUS"));
        let tracks = ebml_elem(0x1654_AE6B, &ebml_elem(0xAE, &te));
        out.push(MkvSample {
            name: "ZZ-TEST-audio-seul.mkv",
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::Error(DemuxError::NoVideoTrack),
        });
    }
    for (name, cid) in [
        ("ZZ-TEST-codec-vp9.mkv", "V_VP9"),
        ("ZZ-TEST-codec-av1.mkv", "V_AV1"),
        ("ZZ-TEST-codec-inconnu.mkv", "V_ZZ_TEST"),
    ] {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: cid,
            codec_private: &[],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::Error(DemuxError::UnsupportedCodec),
        });
    }
    for (name, w, h) in [
        ("ZZ-TEST-dimensions-nulles.mkv", 0u64, 0u64),
        ("ZZ-TEST-largeur-hors-bornes.mkv", 20_000, 1080),
        ("ZZ-TEST-hauteur-hors-bornes.mkv", 1920, 20_000),
    ] {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: w,
            height: h,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::Error(DemuxError::InvalidDimensions),
        });
    }
    {
        let mut seg = make_info(0, 1_000.0); // TimestampScale == 0
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &entry));
        seg.extend_from_slice(&default_cluster());
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
        out.push(MkvSample {
            name: "ZZ-TEST-timescale-zero.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::InvalidTimestamp),
        });
    }

    // 19-28 : ContentEncodings (CF2c-2)
    for (name, algo) in [
        ("ZZ-TEST-zlib.mkv", Some(0u64)),
        ("ZZ-TEST-zlib-defaut.mkv", None),
        ("ZZ-TEST-bzlib.mkv", Some(1)),
        ("ZZ-TEST-lzo.mkv", Some(2)),
        ("ZZ-TEST-comp-inconnue.mkv", Some(99)),
    ] {
        let comp = algo.map(|a| ebml_uint(0x4254, a)).unwrap_or_default();
        let enc = ebml_elem(0x6D80, &ebml_elem(0x6240, &ebml_elem(0x5034, &comp)));
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&default_tracks_with_encoding(enc), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::UnsupportedEncoding),
        });
    }
    {
        let enc = ebml_elem(0x6D80, &ebml_elem(0x6240, &ebml_uint(0x5033, 1))); // Type = encryption
        out.push(MkvSample {
            name: "ZZ-TEST-chiffrement-type.mkv",
            bytes: minimal_mkv(&default_tracks_with_encoding(enc), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::UnsupportedEncoding),
        });
    }
    {
        let enc = ebml_elem(0x6D80, &ebml_elem(0x6240, &ebml_elem(0x5035, &[0x01]))); // ContentEncryption
        out.push(MkvSample {
            name: "ZZ-TEST-chiffrement-element.mkv",
            bytes: minimal_mkv(&default_tracks_with_encoding(enc), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::UnsupportedEncoding),
        });
    }
    {
        let mut ce = ebml_uint(0x5032, 2); // Scope = CodecPrivate
        ce.extend_from_slice(&ebml_elem(0x5034, &ebml_uint(0x4254, 3)));
        let enc = ebml_elem(0x6D80, &ebml_elem(0x6240, &ce));
        out.push(MkvSample {
            name: "ZZ-TEST-encoding-scope-private.mkv",
            bytes: minimal_mkv(&default_tracks_with_encoding(enc), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::UnsupportedEncoding),
        });
    }
    for (name, len) in
        [("ZZ-TEST-strip-geante-65.mkv", MAX_HEADER_STRIP_BYTES + 1), ("ZZ-TEST-strip-geante-512.mkv", 512)]
    {
        let enc = make_header_strip_encoding(&vec![0xAA; len]);
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&default_tracks_with_encoding(enc), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::HeaderStripTooLarge),
        });
    }

    // 29-32 : Lacing vidéo (CF2c-2)
    for (name, flags) in
        [("ZZ-TEST-lacing-xiph.mkv", 0x82u8), ("ZZ-TEST-lacing-fixed.mkv", 0x84u8), ("ZZ-TEST-lacing-ebml.mkv", 0x86u8)]
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        c.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, flags, &[0x01, 0x02, 0x03])));
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::Error(DemuxError::UnsupportedLacing),
        });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        let bg = ebml_elem(0xA0, &ebml_elem(0xA1, &make_block_payload(1, 0, 0x02, &[0x01, 0x02])));
        c.extend_from_slice(&bg);
        out.push(MkvSample {
            name: "ZZ-TEST-lacing-blockgroup.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::Error(DemuxError::UnsupportedLacing),
        });
    }

    // 33-34 : Profondeur EBML > 32 (CF2c-4)
    out.push(MkvSample {
        name: "ZZ-TEST-profondeur-33.mkv",
        bytes: wrap_nested_masters(33),
        expected: MkvExpected::Error(DemuxError::NestingTooDeep),
    });
    out.push(MkvSample {
        name: "ZZ-TEST-profondeur-40.mkv",
        bytes: wrap_nested_masters(40),
        expected: MkvExpected::Error(DemuxError::NestingTooDeep),
    });

    // 35-36 : > 64 pistes (CF2c-4)
    for (name, count) in [("ZZ-TEST-pistes-65.mkv", 65u64), ("ZZ-TEST-pistes-100.mkv", 100u64)] {
        let mut tbody = Vec::new();
        for i in 1..=count {
            let mut te = ebml_uint(0xD7, i);
            te.extend_from_slice(&ebml_uint(0x83, 2));
            tbody.extend_from_slice(&ebml_elem(0xAE, &te));
        }
        out.push(MkvSample {
            name,
            bytes: minimal_mkv(&ebml_elem(0x1654_AE6B, &tbody), &default_cluster()),
            expected: MkvExpected::Error(DemuxError::TooManyTracks),
        });
    }

    // 37-43 : Tailles falsifiées 10 Gio, paquet > 16 Mio, CodecPrivate > 64 Kio, Cues > 8 Mio / > 100 000
    let ten_gib: u64 = 10 * 1024 * 1024 * 1024;
    {
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem_declared_size(0x1853_8067, ten_gib, &[0xEC, 0x81, 0x00]));
        out.push(MkvSample { name: "ZZ-TEST-taille-10gio-segment.mkv", bytes: b, expected: MkvExpected::AnyError });
    }
    {
        let tracks_10g = ebml_elem_declared_size(0x1654_AE6B, ten_gib, &[0xAE, 0x81, 0x00]);
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &tracks_10g));
        out.push(MkvSample { name: "ZZ-TEST-taille-10gio-tracks.mkv", bytes: b, expected: MkvExpected::AnyError });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        c.extend_from_slice(&ebml_elem_declared_size(0xA3, ten_gib, &make_block_payload(1, 0, 0x80, &[0x00])));
        out.push(MkvSample {
            name: "ZZ-TEST-taille-10gio-block.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::AnyError,
        });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        c.extend_from_slice(&ebml_elem_declared_size(
            0xA3,
            (MAX_VIDEO_PACKET_BYTES + 10) as u64,
            &make_block_payload(1, 0, 0x80, &[0x00]),
        ));
        out.push(MkvSample {
            name: "ZZ-TEST-paquet-16mio-plus-1.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::AnyError,
        });
    }
    {
        let mut te = ebml_uint(0xD7, 1);
        te.extend_from_slice(&ebml_uint(0x83, 1));
        te.extend_from_slice(&ebml_elem(0x86, b"V_MPEG4/ISO/AVC"));
        te.extend_from_slice(&ebml_elem_declared_size(0x63A2, (MAX_CODEC_PRIVATE_BYTES + 1) as u64, &[0x01]));
        let tracks = ebml_elem(0x1654_AE6B, &ebml_elem(0xAE, &te));
        out.push(MkvSample {
            name: "ZZ-TEST-codec-private-64k-plus-1.mkv",
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::AnyError,
        });
    }
    {
        let mut seg = make_info(1_000_000, 1_000.0);
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &entry));
        seg.extend_from_slice(&ebml_elem_declared_size(0x1C53_BB6B, MAX_INDEX_BYTES + 1, &[0xBB, 0x80]));
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
        out.push(MkvSample {
            name: "ZZ-TEST-cues-8mio-plus-1.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::IndexTooLarge),
        });
    }
    {
        // 100 001 CuePoints vides (`BB 80` = 2 octets chacun => ~200 Kio, rapide en mémoire).
        let mut cues_body = Vec::with_capacity((MAX_INDEX_ENTRIES as usize + 1) * 2);
        for _ in 0..=MAX_INDEX_ENTRIES {
            cues_body.extend_from_slice(&[0xBB, 0x80]);
        }
        let mut seg = make_info(1_000_000, 1_000.0);
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &entry));
        seg.extend_from_slice(&ebml_elem(0x1C53_BB6B, &cues_body));
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
        out.push(MkvSample {
            name: "ZZ-TEST-cues-100001-entrees.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::IndexTooLarge),
        });
    }

    // 44-47 : SeekHead bouclé / hors fichier / > 64 entrées, CueClusterPosition invalide
    {
        let mut entry = ebml_elem(0x53AB, &0x114D_9B74u32.to_be_bytes()); // SeekHead -> 0 (lui-même)
        entry.extend_from_slice(&ebml_uint(0x53AC, 0));
        let sh = ebml_elem(0x114D_9B74, &ebml_elem(0x4DBB, &entry));
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &sh));
        out.push(MkvSample { name: "ZZ-TEST-seekhead-boucle.mkv", bytes: b, expected: MkvExpected::AnyError });
    }
    {
        let mut entry = ebml_elem(0x53AB, &0x1654_AE6Bu32.to_be_bytes());
        entry.extend_from_slice(&ebml_uint(0x53AC, 999_999));
        let sh = ebml_elem(0x114D_9B74, &ebml_elem(0x4DBB, &entry));
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &sh));
        out.push(MkvSample { name: "ZZ-TEST-seekhead-hors-fichier.mkv", bytes: b, expected: MkvExpected::AnyError });
    }
    {
        let mut sh_body = Vec::new();
        for i in 0..=MAX_SEEKHEAD_ENTRIES {
            let mut e = ebml_elem(0x53AB, &0x1549_A966u32.to_be_bytes());
            e.extend_from_slice(&ebml_uint(0x53AC, u64::from(i)));
            sh_body.extend_from_slice(&ebml_elem(0x4DBB, &e));
        }
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &ebml_elem(0x114D_9B74, &sh_body)));
        out.push(MkvSample {
            name: "ZZ-TEST-seekhead-65-entrees.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::LimitExceeded),
        });
    }
    {
        let mut tp = ebml_uint(0xF7, 1);
        tp.extend_from_slice(&ebml_uint(0xF1, 999_999)); // CueClusterPosition hors fichier
        let mut cp = ebml_uint(0xB3, 0);
        cp.extend_from_slice(&ebml_elem(0xB7, &tp));
        let cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xBB, &cp));
        let mut seg = make_info(1_000_000, 1_000.0);
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &entry));
        seg.extend_from_slice(&cues);
        seg.extend_from_slice(&default_cluster());
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
        out.push(MkvSample {
            name: "ZZ-TEST-cue-hors-fichier.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }

    // 48-58 : VINT invalides, SimpleBlock malformés, troncatures, dépassement parent, flood
    {
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&ebml_elem(0x1853_8067, &[0x00, 0x00, 0x00])); // VINT nul
        out.push(MkvSample {
            name: "ZZ-TEST-vint-nul.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }
    {
        let mut b = ebml_header("matroska");
        b.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x40]); // VINT taille 2 octets tronqué
        out.push(MkvSample {
            name: "ZZ-TEST-vint-tronque.mkv",
            bytes: b,
            expected: MkvExpected::Error(DemuxError::Truncated),
        });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        c.extend_from_slice(&ebml_elem(0xA3, &[0x81, 0x00])); // SimpleBlock 2 octets (trop court)
        out.push(MkvSample {
            name: "ZZ-TEST-simpleblock-trop-court.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        c.extend_from_slice(&ebml_elem(0xA3, &[0x80, 0x00, 0x00, 0x80, 0x01])); // TrackNumber = 0
        out.push(MkvSample {
            name: "ZZ-TEST-simpleblock-track-zero.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }
    {
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 0,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        out.push(MkvSample {
            name: "ZZ-TEST-track-number-zero.mkv",
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }
    for (name, cut) in [
        ("ZZ-TEST-tronque-header.mkv", 12usize),
        ("ZZ-TEST-tronque-seekhead.mkv", 60),
        ("ZZ-TEST-tronque-tracks.mkv", 210),
        ("ZZ-TEST-tronque-cluster.mkv", ref_mkv.len().saturating_sub(80)),
        ("ZZ-TEST-tronque-cues.mkv", ref_mkv.len().saturating_sub(8)),
    ] {
        out.push(MkvSample {
            name,
            bytes: ref_mkv[..cut.min(ref_mkv.len())].to_vec(),
            expected: MkvExpected::AnyError,
        });
    }
    {
        // Enfant dans Tracks qui dépasse la taille de Tracks
        let bad_child = ebml_elem_declared_size(0xAE, 100, &[0xD7, 0x81, 0x01]);
        let tracks = ebml_elem(0x1654_AE6B, &bad_child);
        out.push(MkvSample {
            name: "ZZ-TEST-depassement-parent.mkv",
            bytes: minimal_mkv(&tracks, &default_cluster()),
            expected: MkvExpected::Error(DemuxError::MalformedData),
        });
    }
    {
        // Flood d'éléments Void dans un Cluster (> MAX_DEMUX_STEP_ELEMENTS)
        let entry = make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01],
            width: 1280,
            height: 720,
            content_encodings: None,
        });
        let tracks = ebml_elem(0x1654_AE6B, &entry);
        let mut c = ebml_uint(0xE7, 0);
        for _ in 0..=MAX_DEMUX_STEP_ELEMENTS {
            c.extend_from_slice(&[0xEC, 0x80]); // Void 0 octet
        }
        out.push(MkvSample {
            name: "ZZ-TEST-cluster-flood-void.mkv",
            bytes: minimal_mkv(&tracks, &ebml_elem(0x1F43_B675, &c)),
            expected: MkvExpected::Error(DemuxError::LimitExceeded),
        });
    }

    out
}
