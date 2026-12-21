//! Générateur déterministe de fichiers MKV et MP4 synthétiques avec pistes de sous-titres (ST.21).
//!
//! Toutes les données sont fictives (`ZZ-TEST-*`). Les constructeurs sont compilés seulement avec
//! la fonctionnalité `corpus` et servent de source unique aux tests de ST.7, ST.8 et ST.9.

use crate::corpus::{boxed, hdlr_named, mvhd_v0, stsd_video_with};
use crate::corpus_mkv::{
    SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_elem_declared_size, ebml_header, ebml_id, ebml_size, ebml_uint,
    make_block_payload, make_info, make_video_track_entry,
};

pub const MKV_SUBTITLES_NAME: &str = "ZZ-TEST-sous-titres.mkv";
pub const MKV_COMPRESSED_NAME: &str = "ZZ-TEST-compresse.mkv";
pub const MP4_FILM_NAME: &str = "ZZ-TEST-film.mp4";

pub const SRT_SAMPLE: &[u8] = b"1\n00:00:01,000 --> 00:00:03,000\nZZ-TEST Bonjour\n\n";
pub const SRT_SAMPLE_2: &[u8] = b"2\n00:00:04,000 --> 00:00:06,000\nZZ-TEST Suite\n\n";
pub const ASS_CODEC_PRIVATE: &[u8] = b"[Script Info]\nScriptType: v4.00+\nTitle: ZZ-TEST ASS\nPlayResX: 640\nPlayResY: 360\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,ZZ-TEST Sans,20,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
pub const ASS_SAMPLE: &[u8] = b"Dialogue: 0,0:00:01.50,0:00:03.00,Default,,0,0,0,,ZZ-TEST Bonjour ASS\n";
pub const WEBVTT_SAMPLE: &[u8] = b"WEBVTT\n\n00:00:02.000 --> 00:00:04.000\nZZ-TEST Bonjour WebVTT\n";
pub const VOBSUB_IDX: &[u8] = b"# VobSub index file, v7 (do not modify this line!)\n# ZZ-TEST synthetic\nsize: 720x480\npalette: 000000, ffffff, 808080, c0c0c0, ff0000, 00ff00, 0000ff, ffff00, ff00ff, 00ffff, 800000, 008000, 000080, 808000, 800080, 008080\nid: fra, index: 0\ntimestamp: 00:00:01:000, filepos: 000000000\n";
/// Paquet SPU minimal (en-tête taille + décalage, séquence de contrôle, données RLE).
pub const VOBSUB_SPU: &[u8] = &[
    0x00, 0x21, // taille du paquet SPU
    0x00, 0x04, // décalage de la séquence de contrôle
    0x00, 0x00, // date (début)
    0x00, 0x00, // séquence suivante : aucune
    0x03, 0x00, 0x01, // palette
    0x04, 0x00, 0x01, // alpha
    0x05, 0x00, 0x64, 0x00, 0xC8, 0x00, 0x04, 0x00, 0x02, // coordonnées x1, y1, x2, y2
    0x06, 0x00, 0x01, // couleurs
    0x01, // afficher
    0x02, // masquer
    0xFF, // fin de séquence
    0x00, 0x00, 0x00, 0x00, // deux lignes RLE vides
];

fn pgs_segment(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = kind.to_be_bytes().to_vec();
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Affichage PGS minimal et synthétique : un objet 2 x 2 à quatre couleurs.
pub fn pgs_display_set() -> Vec<u8> {
    let mut pcs = Vec::new();
    pcs.extend_from_slice(&640u16.to_be_bytes());
    pcs.extend_from_slice(&360u16.to_be_bytes());
    pcs.push(0x10);
    pcs.extend_from_slice(&1u16.to_be_bytes());
    pcs.push(0x80);
    pcs.push(0x00);
    pcs.push(0x00);
    pcs.push(1);
    pcs.extend_from_slice(&1u16.to_be_bytes());
    pcs.push(0);
    pcs.push(0);
    pcs.extend_from_slice(&100u16.to_be_bytes());
    pcs.extend_from_slice(&200u16.to_be_bytes());

    let mut wds = vec![1, 0];
    wds.extend_from_slice(&100u16.to_be_bytes());
    wds.extend_from_slice(&200u16.to_be_bytes());
    wds.extend_from_slice(&4u16.to_be_bytes());
    wds.extend_from_slice(&2u16.to_be_bytes());

    let mut pds = vec![0, 0];
    for entree in [[0u8, 0, 0, 0], [235, 128, 128, 255], [81, 90, 240, 255], [145, 54, 34, 255]] {
        pds.extend_from_slice(&entree);
    }

    let mut ods = Vec::new();
    ods.extend_from_slice(&1u16.to_be_bytes());
    ods.push(0xC0);
    ods.extend_from_slice(&2u16.to_be_bytes());
    ods.extend_from_slice(&2u16.to_be_bytes());
    for _ in 0..2 {
        ods.extend_from_slice(&[0xC1, 0x02, 0x00, 0x00]);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&pgs_segment(0x16, &pcs));
    out.extend_from_slice(&pgs_segment(0x17, &wds));
    out.extend_from_slice(&pgs_segment(0x14, &pds));
    out.extend_from_slice(&pgs_segment(0x15, &ods));
    out.extend_from_slice(&pgs_segment(0x80, &[]));
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MkvSubtitleBlock {
    pub timestamp_ms: i16,
    pub duration_ms: Option<u64>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MkvSubtitleTrack {
    pub track_num: u64,
    pub codec_id: String,
    pub language: String,
    pub title: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub default: bool,
    pub codec_private: Vec<u8>,
    pub content_encoding_zlib: bool,
    pub blocks: Vec<MkvSubtitleBlock>,
}

impl MkvSubtitleTrack {
    fn nouveau(track_num: u64, codec_id: &str, language: &str, title: &str) -> Self {
        Self {
            track_num,
            codec_id: codec_id.to_string(),
            language: language.to_string(),
            title: title.to_string(),
            forced: false,
            hearing_impaired: false,
            default: false,
            codec_private: Vec::new(),
            content_encoding_zlib: false,
            blocks: Vec::new(),
        }
    }

    pub fn srt(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            blocks: vec![
                MkvSubtitleBlock { timestamp_ms: 1000, duration_ms: None, data: SRT_SAMPLE.to_vec() },
                MkvSubtitleBlock { timestamp_ms: 4000, duration_ms: Some(2000), data: SRT_SAMPLE_2.to_vec() },
            ],
            ..Self::nouveau(track_num, "S_TEXT/UTF8", language, title)
        }
    }

    pub fn ass(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            codec_private: ASS_CODEC_PRIVATE.to_vec(),
            blocks: vec![MkvSubtitleBlock { timestamp_ms: 1500, duration_ms: None, data: ASS_SAMPLE.to_vec() }],
            ..Self::nouveau(track_num, "S_TEXT/ASS", language, title)
        }
    }

    pub fn pgs(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            blocks: vec![MkvSubtitleBlock { timestamp_ms: 6000, duration_ms: None, data: pgs_display_set() }],
            ..Self::nouveau(track_num, "S_HDMV/PGS", language, title)
        }
    }

    pub fn vobsub(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            codec_private: VOBSUB_IDX.to_vec(),
            blocks: vec![MkvSubtitleBlock { timestamp_ms: 7000, duration_ms: None, data: VOBSUB_SPU.to_vec() }],
            ..Self::nouveau(track_num, "S_VOBSUB", language, title)
        }
    }

    pub fn webvtt(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            blocks: vec![MkvSubtitleBlock { timestamp_ms: 2000, duration_ms: None, data: WEBVTT_SAMPLE.to_vec() }],
            ..Self::nouveau(track_num, "S_TEXT/WEBVTT", language, title)
        }
    }

    pub fn unknown(track_num: u64, language: &str, title: &str) -> Self {
        Self {
            blocks: vec![MkvSubtitleBlock {
                timestamp_ms: 8000,
                duration_ms: None,
                data: b"ZZ-TEST sous-titres inconnu\n".to_vec(),
            }],
            ..Self::nouveau(track_num, "S_ZZ-TEST/INCONNU", language, title)
        }
    }
}

fn content_encodings_zlib() -> Vec<u8> {
    let comp = ebml_uint(0x4254, 0); // ContentCompAlgo = zlib
    let mut enc = Vec::new();
    enc.extend_from_slice(&ebml_uint(0x5032, 1)); // Scope = contenus de trame
    enc.extend_from_slice(&ebml_uint(0x5033, 0)); // Type = compression
    enc.extend_from_slice(&ebml_elem(0x5034, &comp));
    ebml_elem(0x6D80, &ebml_elem(0x6240, &enc))
}

fn make_mkv_subtitle_track_entry(track: &MkvSubtitleTrack) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&ebml_uint(0xD7, track.track_num));
    body.extend_from_slice(&ebml_uint(0x83, 17));
    body.extend_from_slice(&ebml_elem(0x86, track.codec_id.as_bytes()));
    if !track.language.is_empty() {
        body.extend_from_slice(&ebml_elem(0x22_B59C, track.language.as_bytes()));
    }
    if !track.title.is_empty() {
        body.extend_from_slice(&ebml_elem(0x536E, track.title.as_bytes()));
    }
    body.extend_from_slice(&ebml_uint(0x88, u64::from(track.default)));
    if track.forced {
        body.extend_from_slice(&ebml_uint(0x55AA, 1));
    }
    if track.hearing_impaired {
        body.extend_from_slice(&ebml_uint(0x55AB, 1));
    }
    if !track.codec_private.is_empty() {
        body.extend_from_slice(&ebml_elem(0x63A2, &track.codec_private));
    }
    if track.content_encoding_zlib {
        body.extend_from_slice(&content_encodings_zlib());
    }
    ebml_elem(0xAE, &body)
}

fn mkv_video_entry() -> Vec<u8> {
    let avcc = avcc_high_8_bit();
    make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc,
        width: 1280,
        height: 720,
        content_encodings: None,
    })
}

fn mkv_tracks_and_info(tracks: &[MkvSubtitleTrack]) -> (Vec<u8>, Vec<u8>) {
    let mut body = mkv_video_entry();
    let mut fin_max = 0u64;
    for track in tracks {
        body.extend_from_slice(&make_mkv_subtitle_track_entry(track));
        for block in &track.blocks {
            let debut = i64::from(block.timestamp_ms).max(0) as u64;
            let fin = debut + block.duration_ms.unwrap_or_default();
            fin_max = fin_max.max(fin);
        }
    }
    let tracks_elem = ebml_elem(0x1654_AE6B, &body);
    let info = make_info(1_000_000, fin_max.max(8_000) as f64 + 1_000.0);
    (info, tracks_elem)
}

fn cluster_de_blocks(tracks: &[MkvSubtitleTrack]) -> Vec<u8> {
    let mut evenements: Vec<(i64, u64, &MkvSubtitleBlock)> = Vec::new();
    for track in tracks {
        for block in &track.blocks {
            evenements.push((i64::from(block.timestamp_ms), track.track_num, block));
        }
    }
    evenements.sort_by_key(|&(ts, num, _)| (ts, num));
    let mut cbody = ebml_uint(0xE7, 0);
    cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x88, 0x84, 0x21])));
    for (ts, num, block) in evenements {
        let rel = ts.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        let bloc = make_block_payload(num, rel, 0x80, &block.data);
        if let Some(duree) = block.duration_ms {
            let mut groupe = ebml_elem(0xA1, &bloc);
            groupe.extend_from_slice(&ebml_uint(0x9B, duree));
            cbody.extend_from_slice(&ebml_elem(0xA0, &groupe));
        } else {
            cbody.extend_from_slice(&ebml_elem(0xA3, &bloc));
        }
    }
    cbody
}

fn envelopper_mkv(info: &[u8], tracks: &[u8], cluster: &[u8]) -> Vec<u8> {
    let mut segment = Vec::new();
    segment.extend_from_slice(info);
    segment.extend_from_slice(tracks);
    segment.extend_from_slice(cluster);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &segment));
    out
}

/// Construit un MKV synthétique avec une piste vidéo H.264 et les pistes de sous-titres fournies.
pub fn build_mkv_subtitles(tracks: &[MkvSubtitleTrack]) -> Vec<u8> {
    let (info, tracks_elem) = mkv_tracks_and_info(tracks);
    let cluster = ebml_elem(0x1F43_B675, &cluster_de_blocks(tracks));
    envelopper_mkv(&info, &tracks_elem, &cluster)
}

/// Fichier de référence `ZZ-TEST-sous-titres.mkv` : vidéo et pistes SRT, ASS (CodecPrivate) et PGS.
pub fn reference_mkv_subtitles() -> Vec<u8> {
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST SRT");
    srt.default = true;
    srt.forced = true;
    let mut ass = MkvSubtitleTrack::ass(3, "eng", "ZZ-TEST ASS");
    ass.hearing_impaired = true;
    let pgs = MkvSubtitleTrack::pgs(4, "deu", "ZZ-TEST PGS");
    build_mkv_subtitles(&[srt, ass, pgs])
}

/// Fichier de référence avec tous les formats de pistes de sous-titres synthétiques.
pub fn reference_mkv_all_subtitles() -> Vec<u8> {
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST SRT");
    srt.default = true;
    srt.forced = true;
    let mut ass = MkvSubtitleTrack::ass(3, "eng", "ZZ-TEST ASS");
    ass.hearing_impaired = true;
    let pgs = MkvSubtitleTrack::pgs(4, "deu", "ZZ-TEST PGS");
    let vobsub = MkvSubtitleTrack::vobsub(5, "spa", "ZZ-TEST VobSub");
    let webvtt = MkvSubtitleTrack::webvtt(6, "ita", "ZZ-TEST WebVTT");
    let unknown = MkvSubtitleTrack::unknown(7, "por", "ZZ-TEST Inconnu");
    build_mkv_subtitles(&[srt, ass, pgs, vobsub, webvtt, unknown])
}

/// Fichier `ZZ-TEST-compresse.mkv` : piste SRT déclarée compressée zlib (ContentEncoding).
pub fn reference_mkv_compressed() -> Vec<u8> {
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST compresse");
    srt.content_encoding_zlib = true;
    srt.blocks = vec![MkvSubtitleBlock {
        timestamp_ms: 1000,
        duration_ms: None,
        data: vec![0x78, 0x9C, 0x4B, 0xCC, 0xC9, 0x4C, 0x06, 0x00, 0x00, 0x00],
    }];
    build_mkv_subtitles(&[srt])
}

/// Fichier tronqué au milieu du dernier bloc de sous-titres.
pub fn reference_mkv_truncated_block() -> Vec<u8> {
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST tronque");
    srt.blocks = vec![MkvSubtitleBlock {
        timestamp_ms: 1000,
        duration_ms: None,
        data: b"ZZ-TEST-COUPE-MILIEU-DU-BLOC".to_vec(),
    }];
    let complet = build_mkv_subtitles(&[srt]);
    let marqueur = b"ZZ-TEST-COUPE-MILIEU-DU-BLOC";
    let pos = complet.windows(marqueur.len()).position(|w| w == marqueur).expect("marqueur du bloc");
    complet[..pos + marqueur.len() / 2].to_vec()
}

/// Fichier avec un bloc de sous-titres de 1 Mio (mémoire de construction bornée).
pub fn reference_mkv_block_1mib() -> Vec<u8> {
    let srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST bloc 1 Mio");
    let (info, tracks_elem) = mkv_tracks_and_info(&[srt]);
    let data_len = 1024 * 1024;
    let mut cbody = Vec::with_capacity(data_len + 128);
    cbody.extend_from_slice(&ebml_uint(0xE7, 0));
    cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x88, 0x84, 0x21])));
    let block_payload_len = 1 + 2 + 1 + data_len;
    cbody.extend_from_slice(&ebml_id(0xA3));
    cbody.extend_from_slice(&ebml_size(block_payload_len as u64));
    cbody.extend_from_slice(&ebml_size(2));
    cbody.extend_from_slice(&0i16.to_be_bytes());
    cbody.push(0x80);
    let debut = cbody.len();
    cbody.resize(debut + data_len, b'A');
    let cluster = ebml_elem(0x1F43_B675, &cbody);
    drop(cbody);
    envelopper_mkv(&info, &tracks_elem, &cluster)
}

/// Fichier dont la piste de sous-titres porte le numéro 0.
pub fn reference_mkv_track_zero() -> Vec<u8> {
    let srt = MkvSubtitleTrack::srt(0, "fra", "ZZ-TEST piste 0");
    build_mkv_subtitles(&[srt])
}

/// Fichier compact dont le Cluster déclare la taille de 10 millions de blocs minimaux sans les allouer.
pub fn reference_mkv_ten_million_blocks_declared() -> Vec<u8> {
    let srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST 10M blocs");
    let (info, tracks_elem) = mkv_tracks_and_info(&[srt]);
    let cbody = cluster_de_blocks(&[]);
    // Un bloc SimpleBlock minimal fait 6 octets (identifiant, taille, piste, horodatage, drapeaux).
    let cluster = ebml_elem_declared_size(0x1F43_B675, 10_000_000 * 6, &cbody);
    envelopper_mkv(&info, &tracks_elem, &cluster)
}

/// Fichier avec un bloc d'horodatage négatif et une durée maximale.
pub fn reference_mkv_hostile_duration_timestamp() -> Vec<u8> {
    let mut srt = MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST hostile");
    srt.blocks =
        vec![MkvSubtitleBlock { timestamp_ms: i16::MIN, duration_ms: Some(u64::MAX), data: SRT_SAMPLE.to_vec() }];
    build_mkv_subtitles(&[srt])
}

/// Variantes MKV hostiles de ST.21, chacune déterministe et construite sans dépasser 5 Mio.
pub fn mkv_hostile_cases() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (MKV_COMPRESSED_NAME, reference_mkv_compressed()),
        ("ZZ-TEST-tronque-milieu-bloc.mkv", reference_mkv_truncated_block()),
        ("ZZ-TEST-bloc-1mio.mkv", reference_mkv_block_1mib()),
        ("ZZ-TEST-piste-0.mkv", reference_mkv_track_zero()),
        ("ZZ-TEST-10m-blocs.mkv", reference_mkv_ten_million_blocks_declared()),
        ("ZZ-TEST-duree-horodatage-hostiles.mkv", reference_mkv_hostile_duration_timestamp()),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4SubtitleSample {
    pub duration_ms: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4SubtitleTrack {
    pub track_id: u32,
    pub handler: [u8; 4],
    pub sample_entry: [u8; 4],
    pub language: String,
    pub title: String,
    pub default: bool,
    pub use_co64: bool,
    pub samples: Vec<Mp4SubtitleSample>,
}

impl Mp4SubtitleTrack {
    pub fn tx3g(track_id: u32, language: &str, title: &str) -> Self {
        Self {
            track_id,
            handler: *b"text",
            sample_entry: *b"tx3g",
            language: language.to_string(),
            title: title.to_string(),
            default: true,
            use_co64: false,
            samples: vec![
                Mp4SubtitleSample { duration_ms: 1500, data: tx3g_sample("ZZ-TEST Bonjour") },
                Mp4SubtitleSample { duration_ms: 2500, data: tx3g_sample("ZZ-TEST Monde") },
                Mp4SubtitleSample { duration_ms: 2000, data: tx3g_sample("ZZ-TEST Fin") },
            ],
        }
    }

    pub fn clcp(track_id: u32, language: &str, title: &str) -> Self {
        Self {
            track_id,
            handler: *b"clcp",
            sample_entry: *b"clcp",
            language: language.to_string(),
            title: title.to_string(),
            default: false,
            use_co64: false,
            samples: Vec::new(),
        }
    }
}

/// Échantillon tx3g : longueur sur deux octets puis texte UTF-8.
pub fn tx3g_sample(text: &str) -> Vec<u8> {
    let octets = text.as_bytes();
    let len = octets.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(2 + len);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&octets[..len]);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: [u8; 3], body: &[u8]) -> Vec<u8> {
    let mut payload = vec![version];
    payload.extend_from_slice(&flags);
    payload.extend_from_slice(body);
    boxed(kind, &payload)
}

fn mdhd_box(timescale: u32, duration: u32, language: &str) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    p[12..16].copy_from_slice(&timescale.to_be_bytes());
    p[16..20].copy_from_slice(&duration.to_be_bytes());
    let code = language.as_bytes();
    if code.len() == 3 {
        let packed = code.iter().fold(0u16, |acc, letter| (acc << 5) | u16::from(letter.saturating_sub(0x60)));
        p[20..22].copy_from_slice(&packed.to_be_bytes());
    }
    boxed(b"mdhd", &p)
}

fn tkhd_box(track_id: u32, duration: u32, enabled: bool, is_video: bool) -> Vec<u8> {
    let mut p = vec![0u8; 84];
    if enabled {
        p[3] = 1;
    }
    p[12..16].copy_from_slice(&track_id.to_be_bytes());
    p[20..24].copy_from_slice(&duration.to_be_bytes());
    const ONE: i32 = 0x1_0000;
    let matrix: [i32; 9] = [ONE, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000];
    for (i, value) in matrix.iter().enumerate() {
        p[40 + 4 * i..44 + 4 * i].copy_from_slice(&value.to_be_bytes());
    }
    if is_video {
        p[76..80].copy_from_slice(&(1280u32 << 16).to_be_bytes());
        p[80..84].copy_from_slice(&(720u32 << 16).to_be_bytes());
    }
    boxed(b"tkhd", &p)
}

fn stsd_subtitle(fourcc: &[u8; 4]) -> Vec<u8> {
    let mut entry = vec![0u8; 6];
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&0u32.to_be_bytes());
    entry.push(0);
    entry.push(0);
    entry.extend_from_slice(&[0u8; 4]);
    entry.extend_from_slice(&[0u8; 8]);
    entry.extend_from_slice(&0u16.to_be_bytes());
    entry.extend_from_slice(&0u16.to_be_bytes());
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.push(0);
    entry.push(18);
    entry.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    let entry_box = boxed(fourcc, &entry);
    let mut payload = vec![0u8; 4];
    payload.extend_from_slice(&1u32.to_be_bytes());
    payload.extend_from_slice(&entry_box);
    boxed(b"stsd", &payload)
}

fn stts_box(samples: &[Mp4SubtitleSample]) -> Vec<u8> {
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for sample in samples {
        if let Some(last) = entries.last_mut()
            && last.1 == sample.duration_ms
        {
            last.0 += 1;
            continue;
        }
        entries.push((1, sample.duration_ms));
    }
    let mut body = Vec::new();
    body.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (count, delta) in entries {
        body.extend_from_slice(&count.to_be_bytes());
        body.extend_from_slice(&delta.to_be_bytes());
    }
    full_box(b"stts", 0, [0; 3], &body)
}

fn stsc_box(sample_count: usize) -> Vec<u8> {
    let mut body = Vec::new();
    if sample_count == 0 {
        body.extend_from_slice(&0u32.to_be_bytes());
    } else {
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&(sample_count as u32).to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
    }
    full_box(b"stsc", 0, [0; 3], &body)
}

fn stsz_box_default(sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
    for &size in sizes {
        body.extend_from_slice(&size.to_be_bytes());
    }
    full_box(b"stsz", 0, [0; 3], &body)
}

fn stsz_box_hostile(sample_size: u32, sample_count: u32, sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&sample_size.to_be_bytes());
    body.extend_from_slice(&sample_count.to_be_bytes());
    for &size in sizes {
        body.extend_from_slice(&size.to_be_bytes());
    }
    full_box(b"stsz", 0, [0; 3], &body)
}

fn chunk_offset_box(offset: u64, use_co64: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u32.to_be_bytes());
    if use_co64 {
        body.extend_from_slice(&offset.to_be_bytes());
        full_box(b"co64", 0, [0; 3], &body)
    } else {
        body.extend_from_slice(&(offset as u32).to_be_bytes());
        full_box(b"stco", 0, [0; 3], &body)
    }
}

fn empty_chunk_offset_box(use_co64: bool) -> Vec<u8> {
    let body = 0u32.to_be_bytes();
    full_box(if use_co64 { b"co64" } else { b"stco" }, 0, [0; 3], &body)
}

fn mp4_video_track(total_ms: u32, video_offset: u64, video_size: u32) -> Vec<u8> {
    let avcc = avcc_high_8_bit();
    let avcc_box = boxed(b"avcC", &avcc);
    let stsd = stsd_video_with(b"avc1", 1280, 720, &[avcc_box.as_slice()]);
    let stts = full_box(b"stts", 0, [0; 3], &[1u32.to_be_bytes(), 1u32.to_be_bytes(), total_ms.to_be_bytes()].concat());
    let stsc = full_box(
        b"stsc",
        0,
        [0; 3],
        &[1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes(), 1u32.to_be_bytes()].concat(),
    );
    let stsz = stsz_box_hostile(0, 1, &[video_size]);
    let stco = full_box(b"stco", 0, [0; 3], &[1u32.to_be_bytes(), (video_offset as u32).to_be_bytes()].concat());
    let stbl = boxed(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
    let minf = boxed(b"minf", &stbl);
    let mut nom = b"ZZ-TEST-video".to_vec();
    nom.push(0);
    let mdia = boxed(b"mdia", &[mdhd_box(1000, total_ms, "fra"), hdlr_named(b"vide", &nom), minf].concat());
    boxed(b"trak", &[tkhd_box(1, total_ms, true, true), mdia].concat())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mp4Hostile {
    Aucune,
    Stsz10M,
    StcoHorsFichier,
    Echantillon100Mio,
    StsdDouble,
}

fn build_mp4_with_hostile(track: &Mp4SubtitleTrack, hostile: Mp4Hostile) -> Vec<u8> {
    let total_ms: u32 = track.samples.iter().map(|s| s.duration_ms).sum::<u32>().max(1);
    let video_sample = [0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21];
    let mut sub_payload = Vec::new();
    let mut sizes = Vec::new();
    for sample in &track.samples {
        sub_payload.extend_from_slice(&sample.data);
        sizes.push(sample.data.len() as u32);
    }
    let ftyp = crate::corpus::ftyp();
    let mdat_payload = [video_sample.as_slice(), sub_payload.as_slice()].concat();
    let mdat = boxed(b"mdat", &mdat_payload);
    let video_offset = (ftyp.len() + 8) as u64;
    let subtitle_offset = video_offset + video_sample.len() as u64;

    let stsd = stsd_subtitle(&track.sample_entry);
    let mut stbl_children = Vec::new();
    stbl_children.extend_from_slice(&stsd);
    if hostile == Mp4Hostile::StsdDouble {
        stbl_children.extend_from_slice(&stsd);
    }
    stbl_children.extend_from_slice(&stts_box(&track.samples));
    stbl_children.extend_from_slice(&stsc_box(track.samples.len()));
    match hostile {
        Mp4Hostile::Stsz10M => stbl_children.extend_from_slice(&stsz_box_hostile(12, 10_000_000, &[])),
        Mp4Hostile::Echantillon100Mio => stbl_children.extend_from_slice(&stsz_box_hostile(0, 1, &[100 * 1024 * 1024])),
        _ => stbl_children.extend_from_slice(&stsz_box_default(&sizes)),
    }
    if track.samples.is_empty() {
        stbl_children.extend_from_slice(&empty_chunk_offset_box(track.use_co64));
    } else {
        let offset = if hostile == Mp4Hostile::StcoHorsFichier { 4_000_000_000u64 } else { subtitle_offset };
        stbl_children.extend_from_slice(&chunk_offset_box(offset, track.use_co64));
    }
    let stbl = boxed(b"stbl", &stbl_children);
    let nmhd = full_box(b"nmhd", 0, [0; 3], &[]);
    let minf = boxed(b"minf", &[nmhd, stbl].concat());
    let mut nom = track.title.as_bytes().to_vec();
    nom.push(0);
    let mdia =
        boxed(b"mdia", &[mdhd_box(1000, total_ms, &track.language), hdlr_named(&track.handler, &nom), minf].concat());
    let sub_trak = boxed(b"trak", &[tkhd_box(track.track_id, total_ms, track.default, false), mdia].concat());
    let mvhd = mvhd_v0(1000, total_ms);
    let video_trak = mp4_video_track(total_ms, video_offset, video_sample.len() as u32);
    let moov = boxed(b"moov", &[mvhd, video_trak, sub_trak].concat());
    [ftyp, mdat, moov].concat()
}

/// Construit un MP4 synthétique minimal avec une piste vidéo et la piste de sous-titres fournie.
pub fn build_mp4_subtitles(track: &Mp4SubtitleTrack) -> Vec<u8> {
    build_mp4_with_hostile(track, Mp4Hostile::Aucune)
}

/// Fichier `ZZ-TEST-film.mp4` : vidéo H.264 et piste tx3g française.
pub fn reference_mp4_tx3g() -> Vec<u8> {
    build_mp4_subtitles(&Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST sous-titres"))
}

/// Même film tx3g avec un chunk pointé par `co64`.
pub fn reference_mp4_tx3g_co64() -> Vec<u8> {
    let mut track = Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST sous-titres");
    track.use_co64 = true;
    build_mp4_subtitles(&track)
}

/// Film MP4 avec une piste `clcp` (reconnue, non prise en charge par la suite).
pub fn reference_mp4_clcp() -> Vec<u8> {
    build_mp4_subtitles(&Mp4SubtitleTrack::clcp(2, "deu", "ZZ-TEST clcp"))
}

/// `stsz` déclare 10 millions d'échantillons sans table allouée.
pub fn reference_mp4_tx3g_stsz_10m() -> Vec<u8> {
    build_mp4_with_hostile(&Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST stsz 10M"), Mp4Hostile::Stsz10M)
}

/// `stco` pointe hors du fichier.
pub fn reference_mp4_tx3g_stco_out_of_file() -> Vec<u8> {
    build_mp4_with_hostile(&Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST stco hors fichier"), Mp4Hostile::StcoHorsFichier)
}

/// `stsz` déclare un échantillon de 100 Mio sans l'allouer.
pub fn reference_mp4_tx3g_sample_100mib() -> Vec<u8> {
    build_mp4_with_hostile(&Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST 100 Mio"), Mp4Hostile::Echantillon100Mio)
}

/// Deux boîtes `stsd` dans le `stbl` de la piste tx3g.
pub fn reference_mp4_tx3g_duplicate_stsd() -> Vec<u8> {
    build_mp4_with_hostile(&Mp4SubtitleTrack::tx3g(2, "fra", "ZZ-TEST stsd double"), Mp4Hostile::StsdDouble)
}

/// Variantes MP4 hostiles de ST.21, chacune déterministe et construite sans dépasser 5 Mio.
pub fn mp4_hostile_cases() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("ZZ-TEST-stsz-10m.mp4", reference_mp4_tx3g_stsz_10m()),
        ("ZZ-TEST-stco-hors-fichier.mp4", reference_mp4_tx3g_stco_out_of_file()),
        ("ZZ-TEST-echantillon-100mio.mp4", reference_mp4_tx3g_sample_100mib()),
        ("ZZ-TEST-stsd-double.mp4", reference_mp4_tx3g_duplicate_stsd()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use utsushi_ipc::{Container, TrackKind};

    fn probe_ok(bytes: Vec<u8>) -> utsushi_ipc::ProbeInfo {
        crate::probe(Cursor::new(bytes)).expect("la sonde doit accepter le fichier synthétique")
    }

    #[test]
    fn reference_mkv_subtitles_has_video_and_three_subtitle_tracks() {
        let bytes = reference_mkv_subtitles();
        for marqueur in ["S_TEXT/UTF8", "S_TEXT/ASS", "S_HDMV/PGS", "[Script Info]"] {
            assert!(bytes.windows(marqueur.len()).any(|w| w == marqueur.as_bytes()), "{marqueur} absent");
        }
        let info = probe_ok(bytes);
        assert_eq!(info.container, Container::Mkv);
        assert!(info.video.is_some());
        let subs: Vec<_> = info.tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).collect();
        assert_eq!(subs.len(), 3);
        assert_eq!(subs[0].language, Some(*b"fra"));
        assert_eq!(subs[1].language, Some(*b"eng"));
        assert_eq!(subs[2].language, Some(*b"deu"));
        assert!(subs[0].default && subs[0].forced && !subs[0].hearing_impaired);
        assert!(!subs[1].default && !subs[1].forced && subs[1].hearing_impaired);
        assert!(!subs[2].default && !subs[2].forced && !subs[2].hearing_impaired);
        for sub in &subs {
            assert!(sub.title.as_str().starts_with("ZZ-TEST"));
        }
    }

    #[test]
    fn each_mkv_subtitle_constructor_is_accepted_by_probe() {
        let tracks = [
            MkvSubtitleTrack::srt(2, "fra", "ZZ-TEST SRT"),
            MkvSubtitleTrack::ass(2, "eng", "ZZ-TEST ASS"),
            MkvSubtitleTrack::pgs(2, "deu", "ZZ-TEST PGS"),
            MkvSubtitleTrack::vobsub(2, "spa", "ZZ-TEST VobSub"),
            MkvSubtitleTrack::webvtt(2, "ita", "ZZ-TEST WebVTT"),
            MkvSubtitleTrack::unknown(2, "por", "ZZ-TEST Inconnu"),
        ];
        for track in tracks {
            let bytes = build_mkv_subtitles(&[track]);
            assert!(bytes.len() > 64);
            let info = probe_ok(bytes);
            assert_eq!(info.container, Container::Mkv);
            let subs: Vec<_> = info.tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).collect();
            assert_eq!(subs.len(), 1);
        }
        let all = reference_mkv_all_subtitles();
        for marqueur in ["S_VOBSUB", "S_TEXT/WEBVTT", "S_ZZ-TEST/INCONNU", "# VobSub index file"] {
            assert!(all.windows(marqueur.len()).any(|w| w == marqueur.as_bytes()), "{marqueur} absent");
        }
        let info = probe_ok(all);
        assert_eq!(info.tracks.iter().filter(|t| t.kind == TrackKind::Subtitle).count(), 6);
    }

    #[test]
    fn subtitle_payload_samples_are_fictitious_and_recognizable() {
        assert!(SRT_SAMPLE.windows(7).any(|w| w == b"ZZ-TEST"));
        assert!(ASS_CODEC_PRIVATE.windows(13).any(|w| w == b"[Script Info]"));
        assert!(ASS_SAMPLE.windows(7).any(|w| w == b"ZZ-TEST"));
        assert!(WEBVTT_SAMPLE.starts_with(b"WEBVTT"));
        assert!(VOBSUB_IDX.starts_with(b"# VobSub"));
        assert!(!VOBSUB_SPU.is_empty());
        let pgs = pgs_display_set();
        assert!(pgs.starts_with(&[0x00, 0x16]));
        assert!(pgs.windows(4).any(|w| w == [0x00, 0x80, 0x00, 0x00]));
        assert!(pgs.len() > 20);
    }

    #[test]
    fn mp4_tx3g_and_clcp_are_accepted_and_classified_as_subtitle() {
        let bytes = reference_mp4_tx3g();
        for marqueur in [b"isom".as_slice(), b"tx3g", b"ZZ-TEST"] {
            assert!(bytes.windows(marqueur.len()).any(|w| w == marqueur), "{marqueur:?} absent");
        }
        let info = probe_ok(bytes);
        assert_eq!(info.container, Container::Mp4);
        assert!(info.video.is_some());
        let sub = info.tracks.iter().find(|t| t.kind == TrackKind::Subtitle).expect("piste tx3g");
        assert_eq!(sub.language, Some(*b"fra"));
        assert!(sub.title.as_str().starts_with("ZZ-TEST"));
        assert!(sub.default);
        assert!(reference_mp4_tx3g_co64().len() > 64);
        assert!(probe_ok(reference_mp4_tx3g_co64()).tracks.iter().any(|t| t.kind == TrackKind::Subtitle));
        let clcp = reference_mp4_clcp();
        assert!(clcp.windows(4).any(|w| w == b"clcp"));
        let info_clcp = probe_ok(clcp);
        assert!(info_clcp.tracks.iter().any(|t| t.kind == TrackKind::Subtitle));
    }

    #[test]
    fn hostile_mkv_builders_are_deterministic_bounded_and_never_panic_in_probe() {
        let cases = mkv_hostile_cases();
        assert_eq!(cases, mkv_hostile_cases());
        assert!(cases.len() >= 6);
        for (name, bytes) in &cases {
            assert!(name.starts_with("ZZ-TEST-"));
            assert!(!bytes.is_empty());
            assert!(bytes.len() <= 5 * 1024 * 1024, "{name} : {} octets", bytes.len());
            let _ = crate::probe(Cursor::new(bytes.clone()));
        }
        assert!(reference_mkv_block_1mib().len() >= 1024 * 1024);
        assert!(reference_mkv_truncated_block().len() < reference_mkv_subtitles().len() * 4);
        assert!(reference_mkv_ten_million_blocks_declared().len() < 5 * 1024 * 1024);
    }

    #[test]
    fn hostile_mp4_builders_are_deterministic_bounded_and_never_panic_in_probe() {
        let cases = mp4_hostile_cases();
        assert_eq!(cases, mp4_hostile_cases());
        assert!(cases.len() >= 4);
        for (name, bytes) in &cases {
            assert!(name.starts_with("ZZ-TEST-"));
            assert!(!bytes.is_empty());
            assert!(bytes.len() <= 5 * 1024 * 1024, "{name} : {} octets", bytes.len());
            let _ = crate::probe(Cursor::new(bytes.clone()));
        }
        assert!(reference_mp4_tx3g_stsz_10m().windows(4).any(|w| w == 10_000_000u32.to_be_bytes()));
        assert!(reference_mp4_tx3g_sample_100mib().windows(4).any(|w| w == (100u32 * 1024 * 1024).to_be_bytes()));
    }
}
