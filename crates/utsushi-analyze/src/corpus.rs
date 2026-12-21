//! Corpus de fichiers MP4 corrompus, **généré par du code** (aucun fichier personnel, aucun média réel) :
//! le même jeu à chaque exécution, rejoué par les tests de la sonde, ceux du processus d'analyse (1.3) et
//! ceux du décodeur (1.4). Compilé seulement avec la fonctionnalité `corpus`.
//!
//! Chaque échantillon annonce le résultat attendu de la sonde ([`Expected`]) : les cas fabriqués à la main
//! visent une erreur précise, les cas tirés au hasard (graine fixe) exigent seulement « pas de panic,
//! erreur typée ou résultat conforme au contrat ».

use std::path::Path;

use utsushi_ipc::{Codec, Container, PixelFormat, ProbeInfo, Rotation, Title, TrackInfo, TrackKind, VideoInfo};

use crate::ProbeError;

/// Générateur SplitMix64 : une graine, toujours la même suite (aucune dépendance).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Entier dans `0..n` (n > 0).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    pub fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }

    pub fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// Les champs de base d'une sonde : durée, dimensions (0 x 0 sans vidéo), codec et nombre de pistes. Les cas du
/// corpus visent ces champs ; les titres, langues, SAR, rotation et chapitres ont leurs propres tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Core {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    pub tracks: usize,
}

impl Core {
    pub fn of(info: &ProbeInfo) -> Core {
        let (width, height, codec) =
            info.video.as_ref().map_or((0, 0, Codec::Unknown), |v| (v.width, v.height, v.codec));
        Core { duration_ms: info.duration_ms, width, height, codec, tracks: info.tracks.len() }
    }
}

/// Résultat attendu de la sonde sur un échantillon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    Probe(ProbeInfo),
    /// Seuls les champs de base sont vérifiés.
    Core(Core),
    Error(ProbeError),
    /// Une erreur typée, sans exiger laquelle (troncatures : l'erreur dépend de l'endroit de la coupe).
    AnyError,
    /// Résultat libre : pas de panic, erreur typée ou sonde conforme au contrat.
    Unchecked,
}

pub struct Sample {
    pub name: String,
    pub bytes: Vec<u8>,
    pub expected: Expected,
}

// --- Fabrication des boîtes -------------------------------------------------------------------

/// Boîte de taille 32 bits correcte.
pub fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    raw_box(payload.len() as u32 + 8, kind, payload)
}

/// Boîte dont la taille annoncée est celle qu'on donne (mensongère ou non).
pub fn raw_box(size: u32, kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = size.to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

/// Boîte à taille 64 bits (`size` = 1, puis `largesize`), `largesize` donnée telle quelle.
pub fn big_box(kind: &[u8; 4], largesize: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = 1u32.to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(&largesize.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn concat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

pub fn container(kind: &[u8; 4], children: &[&[u8]]) -> Vec<u8> {
    boxed(kind, &children.concat())
}

pub fn ftyp() -> Vec<u8> {
    boxed(b"ftyp", b"isom\0\0\x02\0isomiso2avc1mp41")
}

pub fn mdat(len: usize) -> Vec<u8> {
    boxed(b"mdat", &vec![0xA5; len])
}

/// `mvhd` version 0 : 100 octets de charge, durée en unités de `timescale`.
pub fn mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
    let mut p = vec![0u8; 100];
    p[12..16].copy_from_slice(&timescale.to_be_bytes());
    p[16..20].copy_from_slice(&duration.to_be_bytes());
    boxed(b"mvhd", &p)
}

/// `mvhd` version 1 : 112 octets de charge, durée sur 64 bits.
pub fn mvhd_v1(timescale: u32, duration: u64) -> Vec<u8> {
    let mut p = vec![0u8; 112];
    p[0] = 1;
    p[20..24].copy_from_slice(&timescale.to_be_bytes());
    p[24..32].copy_from_slice(&duration.to_be_bytes());
    boxed(b"mvhd", &p)
}

pub fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut p = vec![0u8; 8];
    p.extend_from_slice(handler);
    p.extend_from_slice(&[0; 12]);
    p.extend_from_slice(b"ZZ\0");
    boxed(b"hdlr", &p)
}

/// `stsd` à une entrée visuelle de 86 octets (taille d'une entrée H.264 sans extension).
pub fn stsd_video(fourcc: &[u8; 4], width: u16, height: u16) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&86u32.to_be_bytes());
    entry.extend_from_slice(fourcc);
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.resize(86, 0);
    let mut p = vec![0u8; 4];
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&entry);
    boxed(b"stsd", &p)
}

/// Piste complète : `trak/mdia/(mdhd, hdlr, minf/stbl/stsd?)`. `stsd` absent : piste sans description.
pub fn trak(handler: &[u8; 4], stsd: Option<&[u8]>) -> Vec<u8> {
    let mdhd = boxed(b"mdhd", &[0; 24]);
    let stbl = container(b"stbl", &stsd.into_iter().collect::<Vec<_>>());
    let minf = container(b"minf", &[&stbl]);
    container(b"trak", &[&container(b"mdia", &[&mdhd, &hdlr(handler), &minf])])
}

/// Piste dont le `stbl` contient exactement `stbl_children` (ordre et doublons au choix).
pub fn trak_with(handler: &[u8; 4], stbl_children: &[&[u8]]) -> Vec<u8> {
    let mdhd = boxed(b"mdhd", &[0; 24]);
    let minf = container(b"minf", &[&container(b"stbl", stbl_children)]);
    container(b"trak", &[&container(b"mdia", &[&mdhd, &hdlr(handler), &minf])])
}

/// Même boîte avec une taille de 0 : elle s'étend jusqu'à la fin de son parent.
pub fn with_size_zero(boxed_bytes: &[u8]) -> Vec<u8> {
    let mut out = boxed_bytes.to_vec();
    out[..4].fill(0);
    out
}

/// Même boîte avec l'en-tête à taille 64 bits (`size` = 1, puis `largesize` exacte).
pub fn with_big_size(boxed_bytes: &[u8]) -> Vec<u8> {
    let kind: [u8; 4] = boxed_bytes[4..8].try_into().unwrap();
    big_box(&kind, boxed_bytes.len() as u64 + 8, &boxed_bytes[8..])
}

pub fn video_trak(fourcc: &[u8; 4], width: u16, height: u16) -> Vec<u8> {
    trak(b"vide", Some(&stsd_video(fourcc, width, height)))
}

pub fn audio_trak() -> Vec<u8> {
    trak(b"soun", Some(&boxed(b"stsd", &[0; 16])))
}

/// Piste audio AAC réelle : entrée `mp4a` (36 octets de champs audio) suivie d'un `esds` de 60 octets de charge, soit
/// une entrée de plus de 86 octets dont l'`esds` tombe là où une entrée vidéo aurait `pasp`.
pub fn audio_trak_mp4a() -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(b"mp4a");
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 8]);
    entry.extend_from_slice(&2u16.to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&(48_000u32 << 16).to_be_bytes());
    entry.extend_from_slice(&boxed(b"esds", &[0x11; 60]));
    let mut p = vec![0u8; 4];
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&(entry.len() as u32 + 4).to_be_bytes());
    p.extend_from_slice(&entry);
    trak(b"soun", Some(&boxed(b"stsd", &p)))
}

/// `stsd` d'une entrée audio (28 octets de champs, `fourcc`) : version du son, canaux et fréquence en 16.16.
pub fn stsd_audio_with(fourcc: &[u8; 4], sound_version: u16, channels: u16, sample_rate: u32) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(fourcc);
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&sound_version.to_be_bytes());
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&channels.to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0; 4]);
    entry.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    let mut p = vec![0u8; 4];
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&(entry.len() as u32 + 4).to_be_bytes());
    p.extend_from_slice(&entry);
    boxed(b"stsd", &p)
}

/// `tkhd` version 0 dont les drapeaux (24 bits) valent `flags` ; le bit 0 est « piste activée ».
pub fn tkhd_v0_flags(flags: u32) -> Vec<u8> {
    let mut p = vec![0u8; 84];
    p[1..4].copy_from_slice(&flags.to_be_bytes()[1..]);
    boxed(b"tkhd", &p)
}

/// `tkhd` de version `version` (0 ou 1), activé, d'identifiant de piste `track_id` (champ `track_ID`).
pub fn tkhd_with_track_id(version: u8, track_id: u32) -> Vec<u8> {
    let (len, id_offset) = if version == 0 { (84, 12) } else { (96, 20) };
    let mut p = vec![0u8; len];
    p[0] = version;
    p[3] = 1;
    p[id_offset..id_offset + 4].copy_from_slice(&track_id.to_be_bytes());
    boxed(b"tkhd", &p)
}

/// 1,0 en virgule fixe 16.16 (matrice d'affichage de `tkhd`).
pub const ONE: i32 = 0x1_0000;
/// Matrices d'affichage (a, b, u, c, d, v, x, y, w) : identité et rotations horaires d'un, deux et trois quarts de tour.
pub const MATRIX_IDENTITY: [i32; 9] = [ONE, 0, 0, 0, ONE, 0, 0, 0, 0x4000_0000];
pub const MATRIX_90: [i32; 9] = [0, ONE, 0, -ONE, 0, 0, 0, 0, 0x4000_0000];
pub const MATRIX_180: [i32; 9] = [-ONE, 0, 0, 0, -ONE, 0, 0, 0, 0x4000_0000];
pub const MATRIX_270: [i32; 9] = [0, -ONE, 0, ONE, 0, 0, 0, 0, 0x4000_0000];

/// `tkhd` version 0 (84 octets de charge) de matrice `matrix`.
pub fn tkhd_v0(matrix: [i32; 9]) -> Vec<u8> {
    let mut p = vec![0u8; 84];
    for (i, value) in matrix.iter().enumerate() {
        p[40 + 4 * i..44 + 4 * i].copy_from_slice(&value.to_be_bytes());
    }
    boxed(b"tkhd", &p)
}

/// `tkhd` version 1 (96 octets de charge, durées sur 64 bits) de matrice `matrix`.
pub fn tkhd_v1(matrix: [i32; 9]) -> Vec<u8> {
    let mut p = vec![0u8; 96];
    p[0] = 1;
    for (i, value) in matrix.iter().enumerate() {
        p[52 + 4 * i..56 + 4 * i].copy_from_slice(&value.to_be_bytes());
    }
    boxed(b"tkhd", &p)
}

/// `pasp` : espacement horizontal et vertical des pixels (le SAR).
pub fn pasp(horizontal: u32, vertical: u32) -> Vec<u8> {
    boxed(b"pasp", &[horizontal.to_be_bytes(), vertical.to_be_bytes()].concat())
}

/// `stsd` d'une entrée visuelle de 86 octets suivie des boîtes enfants `children` (par exemple `pasp`).
pub fn stsd_video_with(fourcc: &[u8; 4], width: u16, height: u16, children: &[&[u8]]) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(fourcc);
    entry.extend_from_slice(&[0; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.resize(82, 0);
    entry.extend_from_slice(&children.concat());
    let mut p = vec![0u8; 4];
    p.extend_from_slice(&1u32.to_be_bytes());
    p.extend_from_slice(&(entry.len() as u32 + 4).to_be_bytes());
    p.extend_from_slice(&entry);
    boxed(b"stsd", &p)
}

/// `mdhd` version 0 de langue ISO 639-2 `code` (trois lettres minuscules) ; `None` : champ à zéro.
pub fn mdhd_language(code: Option<&[u8; 3]>) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    if let Some(code) = code {
        let packed = code.iter().fold(0u16, |acc, letter| (acc << 5) | u16::from(letter - 0x60));
        p[20..22].copy_from_slice(&packed.to_be_bytes());
    }
    boxed(b"mdhd", &p)
}

/// `hdlr` dont le nom est exactement `name` (suivi de rien : l'appelant ajoute l'octet nul s'il le veut).
pub fn hdlr_named(handler: &[u8; 4], name: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; 8];
    p.extend_from_slice(handler);
    p.extend_from_slice(&[0; 12]);
    p.extend_from_slice(name);
    boxed(b"hdlr", &p)
}

/// Piste dont chaque boîte est choisie : `tkhd` facultatif, `mdhd`, `hdlr`, et `stsd` facultatif.
pub fn trak_described(tkhd: Option<&[u8]>, mdhd: &[u8], hdlr: &[u8], stsd: Option<&[u8]>) -> Vec<u8> {
    let stbl = container(b"stbl", &stsd.into_iter().collect::<Vec<_>>());
    let minf = container(b"minf", &[&stbl]);
    let mdia = container(b"mdia", &[mdhd, hdlr, &minf]);
    let mut children: Vec<&[u8]> = tkhd.into_iter().collect();
    children.push(&mdia);
    container(b"trak", &children)
}

/// `chpl` (chapitres de Nero) : version 1, un compte sur un octet, puis (début en 100 ns, titre) par chapitre.
/// Le compte annoncé est `announced` (qui peut mentir) ; les titres sont écrits tels quels, 255 octets au plus.
pub fn chpl_v1(announced: u8, chapters: &[(u64, &[u8])]) -> Vec<u8> {
    let mut p = vec![1, 0, 0, 0, 0, 0, 0, 0, announced];
    for (start, title) in chapters {
        p.extend_from_slice(&start.to_be_bytes());
        p.push(title.len() as u8);
        p.extend_from_slice(title);
    }
    boxed(b"chpl", &p)
}

/// Un film de référence : `ftyp`, `mdat`, puis `moov` (durée 12 s, H.264 1920x1080, une piste audio).
pub fn reference_moov() -> Vec<u8> {
    container(b"moov", &[&mvhd_v0(1000, 12_000), &video_trak(b"avc1", 1920, 1080), &audio_trak()])
}

pub fn reference_file() -> Vec<u8> {
    concat(&[&ftyp(), &mdat(16), &reference_moov()])
}

/// La sonde du film de référence : le nom des pistes est celui du handler de la fabrication (`ZZ`).
pub fn reference_info() -> ProbeInfo {
    let mut video_track = TrackInfo::basic(TrackKind::Video, None, Title::sanitized("ZZ"));
    video_track.codec = Codec::H264;
    let audio_track = TrackInfo::basic(TrackKind::Audio, None, Title::sanitized("ZZ"));
    ProbeInfo {
        container: Container::Mp4,
        duration_ms: 12_000,
        video: Some(VideoInfo {
            width: 1920,
            height: 1080,
            codec: Codec::H264,
            pixel_format: PixelFormat::Unknown,
            sar: None,
            rotation: Rotation::Deg0,
        }),
        tracks: vec![video_track, audio_track],
        chapters: Vec::new(),
    }
}

fn movie(mvhd: &[u8], traks: &[Vec<u8>]) -> Vec<u8> {
    let mut children: Vec<&[u8]> = vec![mvhd];
    children.extend(traks.iter().map(Vec::as_slice));
    concat(&[&ftyp(), &container(b"moov", &children)])
}

fn movie_refs(mvhd: &[u8], traks: &[&[u8]]) -> Vec<u8> {
    let mut children: Vec<&[u8]> = vec![mvhd];
    children.extend_from_slice(traks);
    concat(&[&ftyp(), &container(b"moov", &children)])
}

fn info(duration_ms: u64, width: u32, height: u32, codec: Codec, tracks: usize) -> Expected {
    Expected::Core(Core { duration_ms, width, height, codec, tracks })
}

// --- Le corpus ---------------------------------------------------------------------------------

/// Tout le corpus, dans un ordre stable : fichiers valides de contrôle, cas fabriqués, troncatures,
/// mutations tirées au hasard (graine fixe).
pub fn samples() -> Vec<Sample> {
    let mut out = Vec::new();
    let mut add = |name: &str, bytes: Vec<u8>, expected: Expected| {
        out.push(Sample { name: name.to_string(), bytes, expected });
    };

    // Valides : la sonde doit les accepter, sinon un refus ne prouve rien.
    add("valide-reference", reference_file(), Expected::Probe(reference_info()));
    add("valide-moov-avant-mdat", concat(&[&ftyp(), &reference_moov(), &mdat(16)]), Expected::Probe(reference_info()));
    add(
        "valide-mdat-tronque-apres-moov",
        concat(&[&ftyp(), &reference_moov(), &mdat(16)[..10]]),
        Expected::Probe(reference_info()),
    );
    add(
        "valide-mvhd-v1",
        movie(&mvhd_v1(90_000, 9_000_000), &[video_trak(b"hvc1", 3840, 2160)]),
        info(100_000, 3840, 2160, Codec::Hevc, 1),
    );
    add(
        "valide-moov-taille-zero",
        concat(&[&ftyp(), &raw_box(0, b"moov", &[&mvhd_v0(1000, 500)[..], &video_trak(b"av01", 640, 360)].concat())]),
        info(500, 640, 360, Codec::Av1, 1),
    );
    add(
        "valide-mdat-taille-64-bits",
        concat(&[&ftyp(), &big_box(b"mdat", 16 + 8, &[0; 8]), &reference_moov()]),
        Expected::Probe(reference_info()),
    );
    add(
        "valide-boite-inconnue-uuid",
        concat(&[&ftyp(), &boxed(b"uuid", &[7; 40]), &reference_moov()]),
        Expected::Probe(reference_info()),
    );
    add(
        "valide-video-et-audio-mp4a",
        movie(&mvhd_v0(1000, 3000), &[video_trak(b"avc1", 1280, 720), audio_trak_mp4a()]),
        info(3000, 1280, 720, Codec::H264, 2),
    );
    add(
        "video-stsd-boite-enfant-tronquee",
        movie(
            &mvhd_v0(1000, 1000),
            &[trak(b"vide", Some(&stsd_video_with(b"avc1", 640, 480, &[&raw_box(500, b"pasp", &[0; 8])])))],
        ),
        Expected::Error(ProbeError::BoxOverflow),
    );
    add("valide-audio-seul", movie(&mvhd_v0(1000, 3000), &[audio_trak()]), info(3000, 0, 0, Codec::Unknown, 1));
    add(
        "valide-codec-inconnu",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"zzzz", 320, 240)]),
        info(1000, 320, 240, Codec::Unknown, 1),
    );
    add(
        "valide-vp9",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"vp09", 320, 240)]),
        info(1000, 320, 240, Codec::Vp9, 1),
    );
    add(
        "valide-video-zero-par-zero",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", 0, 0)]),
        info(1000, 0, 0, Codec::Unknown, 1),
    );
    add("valide-64-pistes", movie(&mvhd_v0(1000, 1000), &vec![audio_trak(); 64]), info(1000, 0, 0, Codec::Unknown, 64));
    add(
        "valide-fin-de-duree-7-jours",
        movie(&mvhd_v0(1000, 604_800_000), &[]),
        info(604_800_000, 0, 0, Codec::Unknown, 0),
    );
    // Un nombre d'entrées mensonger n'est jamais parcouru : seule la première entrée est lue.
    let mut stsd_nombre = stsd_video(b"avc1", 1280, 720);
    stsd_nombre[12..16].copy_from_slice(&u32::MAX.to_be_bytes());
    add(
        "valide-stsd-nombre-d-entrees-enorme",
        movie(&mvhd_v0(1000, 2000), &[trak(b"vide", Some(&stsd_nombre))]),
        info(2000, 1280, 720, Codec::H264, 1),
    );

    // En-tête et signature.
    add("vide", Vec::new(), Expected::Error(ProbeError::Truncated));
    add("sept-octets", vec![0, 0, 0, 8, b'f', b't', b'y'], Expected::Error(ProbeError::Truncated));
    add("pas-un-mp4-texte", b"Ceci est un texte, pas une video.".to_vec(), Expected::Error(ProbeError::NotMp4));
    add("pas-un-mp4-zeros", vec![0; 64], Expected::Error(ProbeError::NotMp4));
    add("matroska", [&[0x1A, 0x45, 0xDF, 0xA3][..], &[0x9F; 60]].concat(), Expected::Error(ProbeError::BoxOverflow));
    add("moov-en-premier", concat(&[&reference_moov(), &ftyp()]), Expected::Error(ProbeError::NotMp4));
    add("ftyp-seul", ftyp(), Expected::Error(ProbeError::MissingMoov));
    add("ftyp-et-mdat-sans-moov", concat(&[&ftyp(), &mdat(64)]), Expected::Error(ProbeError::MissingMoov));

    // Tailles de boîtes mensongères.
    add("ftyp-taille-4", raw_box(4, b"ftyp", b"isomisomisom"), Expected::Error(ProbeError::InvalidBoxSize));
    add(
        "boite-taille-7",
        concat(&[&ftyp(), &raw_box(7, b"free", &[0; 8])]),
        Expected::Error(ProbeError::InvalidBoxSize),
    );
    add(
        "taille-64-bits-trop-petite",
        concat(&[&ftyp(), &big_box(b"mdat", 15, &[0; 8])]),
        Expected::Error(ProbeError::InvalidBoxSize),
    );
    add(
        "taille-64-bits-maximale",
        concat(&[&ftyp(), &big_box(b"mdat", u64::MAX, &[0; 8])]),
        Expected::Error(ProbeError::BoxOverflow),
    );
    add(
        "taille-64-bits-2-puissance-63",
        concat(&[&ftyp(), &big_box(b"mdat", 1 << 63, &[0; 8])]),
        Expected::Error(ProbeError::BoxOverflow),
    );
    add(
        "taille-64-bits-tronquee",
        concat(&[&ftyp(), &1u32.to_be_bytes(), b"mdat", &[0; 4]]),
        Expected::Error(ProbeError::Truncated),
    );
    add(
        "ftyp-taille-32-bits-maximale",
        raw_box(u32::MAX, b"ftyp", &ftyp()[8..]),
        Expected::Error(ProbeError::BoxOverflow),
    );
    add(
        "mdat-plus-grand-que-le-fichier",
        concat(&[&ftyp(), &raw_box(1_000_000, b"mdat", &[0; 32]), &reference_moov()]),
        Expected::Error(ProbeError::BoxOverflow),
    );
    add(
        "moov-plus-grand-que-le-fichier",
        concat(&[&ftyp(), &raw_box(5000, b"moov", &mvhd_v0(1000, 1000))]),
        Expected::Error(ProbeError::BoxOverflow),
    );
    {
        // Le fils annonce plus d'octets que son parent n'en a, tout en restant dans le fichier.
        let trop_long = raw_box(400, b"trak", &[0; 8]);
        add(
            "enfant-deborde-du-parent",
            concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &trop_long]), &[0; 600]]),
            Expected::Error(ProbeError::BoxOverflow),
        );
    }
    add(
        "restes-de-trois-octets-dans-moov",
        concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &[0, 0, 0]])]),
        Expected::Error(ProbeError::Truncated),
    );

    // Champs de mvhd.
    add("moov-vide", concat(&[&ftyp(), &boxed(b"moov", &[])]), Expected::Error(ProbeError::MissingMvhd));
    add(
        "moov-sans-mvhd",
        concat(&[&ftyp(), &container(b"moov", &[&video_trak(b"avc1", 640, 480)])]),
        Expected::Error(ProbeError::MissingMvhd),
    );
    add(
        "mvhd-trop-court",
        concat(&[&ftyp(), &container(b"moov", &[&boxed(b"mvhd", &[0; 10])])]),
        Expected::Error(ProbeError::BoxTooShort),
    );
    add(
        "mvhd-v0-charge-de-19-octets",
        concat(&[&ftyp(), &container(b"moov", &[&boxed(b"mvhd", &[0; 19])])]),
        Expected::Error(ProbeError::BoxTooShort),
    );
    add(
        "mvhd-v1-charge-de-31-octets",
        concat(&[&ftyp(), &container(b"moov", &[&boxed(b"mvhd", &[&[1][..], &[0; 30]].concat())])]),
        Expected::Error(ProbeError::BoxTooShort),
    );
    add(
        "mvhd-version-2",
        concat(&[&ftyp(), &container(b"moov", &[&boxed(b"mvhd", &[&[2][..], &[0; 99]].concat())])]),
        Expected::Error(ProbeError::UnsupportedMvhdVersion),
    );
    add(
        "mvhd-version-255",
        concat(&[&ftyp(), &container(b"moov", &[&boxed(b"mvhd", &[&[255][..], &[0; 99]].concat())])]),
        Expected::Error(ProbeError::UnsupportedMvhdVersion),
    );
    add("echelle-de-temps-zero", movie(&mvhd_v0(0, 1000), &[]), Expected::Error(ProbeError::ZeroTimescale));
    add("echelle-de-temps-zero-v1", movie(&mvhd_v1(0, 1000), &[]), Expected::Error(ProbeError::ZeroTimescale));
    // Durée inconnue : toutes les valeurs à 1 (ISO 14496-12) donnent 0, qui veut dire « inconnue » (le
    // contrat n'a pas d'autre moyen de le dire) ; ce n'est ni une erreur ni une durée inventée.
    add("duree-inconnue-v0", movie(&mvhd_v0(1000, u32::MAX), &[]), info(0, 0, 0, Codec::Unknown, 0));
    add("duree-inconnue-v0-echelle-1", movie(&mvhd_v0(1, u32::MAX), &[]), info(0, 0, 0, Codec::Unknown, 0));
    add("duree-inconnue-v1", movie(&mvhd_v1(1000, u64::MAX), &[]), info(0, 0, 0, Codec::Unknown, 0));
    add(
        "duree-inconnue-v1-echelle-maximale",
        movie(&mvhd_v1(u32::MAX, u64::MAX), &[]),
        info(0, 0, 0, Codec::Unknown, 0),
    );
    add(
        "duree-inconnue-avec-video",
        movie(&mvhd_v0(90_000, u32::MAX), &[video_trak(b"avc1", 640, 480)]),
        info(0, 640, 480, Codec::H264, 1),
    );
    add(
        "duree-presque-inconnue-v0",
        movie(&mvhd_v0(1, u32::MAX - 1), &[]),
        Expected::Error(ProbeError::DurationOutOfRange),
    );
    add(
        "duree-presque-inconnue-v1",
        movie(&mvhd_v1(1, u64::MAX - 1), &[]),
        Expected::Error(ProbeError::DurationOutOfRange),
    );
    add("duree-inconnue-echelle-zero", movie(&mvhd_v0(0, u32::MAX), &[]), Expected::Error(ProbeError::ZeroTimescale));
    add(
        "duree-7-jours-plus-1-ms",
        movie(&mvhd_v0(1000, 604_800_001), &[]),
        Expected::Error(ProbeError::DurationOutOfRange),
    );
    add(
        "duree-i64-maximale",
        movie(&mvhd_v1(1000, i64::MAX as u64), &[]),
        Expected::Error(ProbeError::DurationOutOfRange),
    );

    // Pistes et descriptions d'image.
    add("65-pistes", movie(&mvhd_v0(1000, 1000), &vec![audio_trak(); 65]), Expected::Error(ProbeError::TooManyTracks));
    add(
        "256-pistes",
        movie(&mvhd_v0(1000, 1000), &vec![audio_trak(); 256]),
        Expected::Error(ProbeError::TooManyTracks),
    );
    add(
        "piste-video-sans-stsd",
        movie(&mvhd_v0(1000, 1000), &[trak(b"vide", None)]),
        Expected::Error(ProbeError::MissingSampleEntry),
    );
    add(
        "stsd-zero-entree",
        movie(&mvhd_v0(1000, 1000), &[trak(b"vide", Some(&boxed(b"stsd", &[0; 44])))]),
        Expected::Error(ProbeError::MissingSampleEntry),
    );
    {
        let mut entree_courte = stsd_video(b"avc1", 640, 480);
        entree_courte[16..20].copy_from_slice(&10u32.to_be_bytes());
        add(
            "stsd-entree-de-10-octets",
            movie(&mvhd_v0(1000, 1000), &[trak(b"vide", Some(&entree_courte))]),
            Expected::Error(ProbeError::MissingSampleEntry),
        );
        let mut entree_enorme = stsd_video(b"avc1", 640, 480);
        entree_enorme[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        add(
            "stsd-entree-de-4-gigaoctets",
            movie(&mvhd_v0(1000, 1000), &[trak(b"vide", Some(&entree_enorme))]),
            Expected::Error(ProbeError::MissingSampleEntry),
        );
    }
    add(
        "stsd-tronque-a-20-octets",
        movie(&mvhd_v0(1000, 1000), &[trak(b"vide", Some(&boxed(b"stsd", &[0; 12])))]),
        Expected::Error(ProbeError::MissingSampleEntry),
    );
    add(
        "hdlr-trop-court",
        movie(&mvhd_v0(1000, 1000), &[container(b"trak", &[&container(b"mdia", &[&boxed(b"hdlr", &[0; 8])])])]),
        Expected::Error(ProbeError::BoxTooShort),
    );
    add(
        "dimensions-maximales",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", u16::MAX, u16::MAX)]),
        Expected::Error(ProbeError::DimensionOutOfRange),
    );
    add(
        "largeur-16385",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", 16_385, 100)]),
        Expected::Error(ProbeError::DimensionOutOfRange),
    );
    add(
        "hauteur-nulle",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", 1920, 0)]),
        Expected::Error(ProbeError::InvalidDimensions),
    );
    add(
        "largeur-nulle",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", 0, 1080)]),
        Expected::Error(ProbeError::InvalidDimensions),
    );

    // Boucles, profondeur et inondations de boîtes minuscules : bornées par le nombre de boîtes.
    add(
        "inondation-de-boites-de-8-octets-dans-moov",
        concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &boxed(b"free", &[]).repeat(5000)])]),
        Expected::Error(ProbeError::TooManyBoxes),
    );
    add(
        "inondation-de-boites-de-8-octets-au-sommet",
        concat(&[&ftyp(), &boxed(b"free", &[]).repeat(5000), &reference_moov()]),
        Expected::Error(ProbeError::TooManyBoxes),
    );
    add(
        "inondation-de-pistes-minuscules",
        concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &boxed(b"trak", &[]).repeat(60)])]),
        info(1000, 0, 0, Codec::Unknown, 60),
    );
    add(
        "boites-de-8-octets-juste-sous-la-limite",
        concat(&[&ftyp(), &boxed(b"free", &[]).repeat(1900), &reference_moov()]),
        Expected::Probe(reference_info()),
    );
    {
        // `trak/mdia/mdia/mdia/...` : seuls les enfants attendus sont ouverts, le reste est sauté.
        let mut profond = boxed(b"mdia", &[]);
        for _ in 0..3000 {
            profond = boxed(b"mdia", &profond);
        }
        add(
            "profondeur-3000-mdia-dans-mdia",
            movie(&mvhd_v0(1000, 1000), &[container(b"trak", &[&profond])]),
            info(1000, 0, 0, Codec::Unknown, 1),
        );
        let mut piege = boxed(b"trak", &[]);
        for _ in 0..3000 {
            piege = boxed(b"trak", &piege);
        }
        add(
            "profondeur-3000-trak-dans-trak",
            concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &piege])]),
            info(1000, 0, 0, Codec::Unknown, 1),
        );
        let mut moov_profond = boxed(b"moov", &mvhd_v0(1000, 1000));
        for _ in 0..3000 {
            moov_profond = boxed(b"moov", &moov_profond);
        }
        add(
            "profondeur-3000-moov-dans-moov",
            concat(&[&ftyp(), &moov_profond]),
            Expected::Error(ProbeError::MissingMvhd),
        );
        let mut stbl_profond = stsd_video(b"avc1", 640, 480);
        for _ in 0..3000 {
            stbl_profond = boxed(b"stbl", &stbl_profond);
        }
        add(
            "profondeur-3000-stbl-dans-stbl",
            movie(
                &mvhd_v0(1000, 1000),
                &[container(b"trak", &[&container(b"mdia", &[&hdlr(b"vide"), &container(b"minf", &[&stbl_profond])])])],
            ),
            Expected::Error(ProbeError::MissingSampleEntry),
        );
    }
    add(
        "deux-moov-le-premier-est-vide",
        concat(&[&ftyp(), &boxed(b"moov", &[]), &reference_moov()]),
        Expected::Error(ProbeError::MissingMvhd),
    );
    add(
        "deux-pistes-video-la-premiere-compte",
        movie(&mvhd_v0(1000, 1000), &[video_trak(b"avc1", 640, 480), video_trak(b"hvc1", 1920, 1080)]),
        info(1000, 640, 480, Codec::H264, 2),
    );

    // 64 pistes : la limite est acceptée, quelle que soit la place de la piste vidéo ; 65 est refusé.
    {
        let audio = audio_trak();
        let video = video_trak(b"avc1", 1280, 720);
        let mut derniere: Vec<&[u8]> = vec![&audio; 63];
        derniere.push(&video);
        add(
            "64-pistes-video-en-derniere",
            movie_refs(&mvhd_v0(1000, 1000), &derniere),
            info(1000, 1280, 720, Codec::H264, 64),
        );
        let mut premiere: Vec<&[u8]> = vec![&video];
        premiere.extend(vec![&audio[..]; 63]);
        add(
            "64-pistes-video-en-premiere",
            movie_refs(&mvhd_v0(1000, 1000), &premiere),
            info(1000, 1280, 720, Codec::H264, 64),
        );
        let mut trop: Vec<&[u8]> = vec![&audio; 64];
        trop.push(&video);
        add(
            "65-pistes-video-en-derniere",
            movie_refs(&mvhd_v0(1000, 1000), &trop),
            Expected::Error(ProbeError::TooManyTracks),
        );
    }

    // Taille 0 sur une boîte enfant : elle va jusqu'à la fin de son parent (la suivante est avalée).
    {
        let video = video_trak(b"avc1", 640, 480);
        let stsd = stsd_video(b"avc1", 640, 480);
        add(
            "trak-taille-zero-derniere",
            movie(&mvhd_v0(1000, 1000), &[with_size_zero(&video)]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "trak-taille-zero-avale-la-suivante",
            movie(&mvhd_v0(1000, 1000), &[with_size_zero(&video), audio_trak()]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "stsd-taille-zero-derniere",
            movie(&mvhd_v0(1000, 1000), &[trak_with(b"vide", &[&with_size_zero(&stsd)])]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "stsd-taille-zero-avale-la-suivante",
            movie(&mvhd_v0(1000, 1000), &[trak_with(b"vide", &[&with_size_zero(&stsd), &boxed(b"stts", &[0; 8])])]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "mvhd-taille-zero-derniere",
            concat(&[&ftyp(), &container(b"moov", &[&with_size_zero(&mvhd_v0(1000, 2000))])]),
            info(2000, 0, 0, Codec::Unknown, 0),
        );
        add(
            "hdlr-taille-zero-avale-minf",
            movie(
                &mvhd_v0(1000, 1000),
                &[container(b"trak", &[&container(b"mdia", &[&with_size_zero(&hdlr(b"vide")), &boxed(b"minf", &[])])])],
            ),
            Expected::Error(ProbeError::MissingSampleEntry),
        );
    }

    // Taille 64 bits sur une boîte enfant.
    {
        let video = video_trak(b"avc1", 640, 480);
        add(
            "trak-taille-64-bits",
            movie(&mvhd_v0(1000, 1000), &[with_big_size(&video)]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "stsd-taille-64-bits",
            movie(&mvhd_v0(1000, 1000), &[trak_with(b"vide", &[&with_big_size(&stsd_video(b"avc1", 640, 480))])]),
            info(1000, 640, 480, Codec::H264, 1),
        );
        add(
            "mvhd-taille-64-bits",
            concat(&[&ftyp(), &container(b"moov", &[&with_big_size(&mvhd_v0(1000, 2000))])]),
            info(2000, 0, 0, Codec::Unknown, 0),
        );
        add(
            "moov-taille-64-bits",
            concat(&[&ftyp(), &with_big_size(&container(b"moov", &[&mvhd_v0(1000, 2000)]))]),
            info(2000, 0, 0, Codec::Unknown, 0),
        );
        add(
            "trak-taille-64-bits-trop-petite",
            movie(&mvhd_v0(1000, 1000), &[big_box(b"trak", 15, &[0; 8])]),
            Expected::Error(ProbeError::InvalidBoxSize),
        );
        add(
            "trak-taille-64-bits-deborde-du-moov",
            movie(&mvhd_v0(1000, 1000), &[big_box(b"trak", 10_000, &[0; 8])]),
            Expected::Error(ProbeError::BoxOverflow),
        );
        add(
            "trak-taille-64-bits-maximale",
            movie(&mvhd_v0(1000, 1000), &[big_box(b"trak", u64::MAX, &[0; 8])]),
            Expected::Error(ProbeError::BoxOverflow),
        );
        add(
            "trak-taille-64-bits-coupee-par-le-parent",
            concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &[0, 0, 0, 1], b"trak", &[0; 3]])]),
            Expected::Error(ProbeError::Truncated),
        );
    }

    // Boîtes qui ne doivent apparaître qu'une fois (mvhd, mdia, hdlr, minf, stbl, stsd) : un doublon est
    // refusé (`DuplicateBox`), jamais « la première gagne » en silence. Contrôlé dans toutes les boîtes
    // lues, c'est-à-dire jusqu'à la première piste vidéo incluse ; une piste placée après elle n'est pas
    // ouverte, son contenu n'est donc pas contrôlé.
    {
        let video = video_trak(b"avc1", 640, 480);
        let mdhd = boxed(b"mdhd", &[0; 24]);
        let stsd = stsd_video(b"avc1", 640, 480);
        let stbl = container(b"stbl", &[&stsd]);
        let minf = container(b"minf", &[&stbl]);
        let trak_de = |mdia_children: &[&[u8]]| container(b"trak", &[&container(b"mdia", mdia_children)]);
        let films = |trak: Vec<u8>| movie(&mvhd_v0(1000, 1000), &[trak]);
        let cas = [
            ("mvhd-duplique", movie_refs(&mvhd_v0(1000, 1000), &[&mvhd_v0(2000, 2000), &video])),
            (
                "mvhd-duplique-identique-apres-les-pistes",
                concat(&[&ftyp(), &container(b"moov", &[&mvhd_v0(1000, 1000), &video, &mvhd_v0(1000, 1000)])]),
            ),
            ("hdlr-duplique", films(trak_de(&[&mdhd, &hdlr(b"vide"), &hdlr(b"vide"), &minf]))),
            ("hdlr-duplique-de-types-differents", films(trak_de(&[&mdhd, &hdlr(b"vide"), &hdlr(b"soun"), &minf]))),
            (
                "hdlr-duplique-dans-une-piste-audio",
                movie(&mvhd_v0(1000, 1000), &[trak_de(&[&hdlr(b"soun"), &hdlr(b"soun")]), video.clone()]),
            ),
            ("minf-duplique", films(trak_de(&[&mdhd, &hdlr(b"vide"), &minf, &minf]))),
            ("stbl-duplique", films(trak_de(&[&hdlr(b"vide"), &container(b"minf", &[&stbl, &stbl])]))),
            ("stsd-duplique", films(trak_with(b"vide", &[&stsd, &stsd]))),
            (
                "mdia-duplique",
                films(container(
                    b"trak",
                    &[&container(b"mdia", &[&hdlr(b"vide"), &minf]), &container(b"mdia", &[&hdlr(b"vide"), &minf])],
                )),
            ),
        ];
        for (name, bytes) in cas {
            add(name, bytes, Expected::Error(ProbeError::DuplicateBox));
        }
        // Depuis 2.1 chaque piste est décrite (nature, langue, nom) : une piste abîmée après la vidéo est refusée aussi.
        add(
            "doublon-dans-une-piste-apres-la-video",
            movie(&mvhd_v0(1000, 1000), &[video.clone(), trak_de(&[&hdlr(b"vide"), &hdlr(b"vide")])]),
            Expected::Error(ProbeError::DuplicateBox),
        );
        add(
            "deux-moov-le-second-est-ignore",
            concat(&[&ftyp(), &reference_moov(), &container(b"moov", &[&mvhd_v0(1000, 1000), &mvhd_v0(1000, 1000)])]),
            Expected::Probe(reference_info()),
        );
    }

    // Troncatures : chaque préfixe strict du film de référence (le `moov` est à la fin) est refusé.
    let reference = reference_file();
    for cut in 0..reference.len() {
        add(&format!("tronque-a-{cut}"), reference[..cut].to_vec(), Expected::AnyError);
    }

    // Mutations tirées au hasard, graine fixe : octets modifiés, champs de taille remplacés, coupes, ajouts.
    let mut rng = Rng::new(0xC0FF_EE15);
    for index in 0..120 {
        let bytes = mutate(&mut rng, &reference);
        add(&format!("mutation-{index}"), bytes, Expected::Unchecked);
    }
    for index in 0..30 {
        let len = rng.below(300);
        let bytes: Vec<u8> = ftyp().into_iter().chain((0..len).map(|_| rng.byte())).collect();
        add(&format!("octets-aleatoires-apres-ftyp-{index}"), bytes, Expected::Unchecked);
    }

    // --- Echantillons AVI corrompus / hostiles (F.6a) ---
    add("avi-riff-taille-invalide", b"RIFF\x02\x00\x00\x00AVI ".to_vec(), Expected::Error(ProbeError::InvalidBoxSize));
    add(
        "avi-tronque-hdrl",
        b"RIFF\xFF\x00\x00\x00AVI LIST\x80\x00\x00\x00hdrl".to_vec(),
        Expected::Error(ProbeError::Truncated),
    );
    {
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[4..8].copy_from_slice(b"H264");
        let mut strl_body = riff_chunk(b"strh", &strh);
        strl_body.extend_from_slice(&riff_chunk(b"strf", &[0u8; 16]));
        let mut hdrl_body = riff_chunk(b"avih", &[0u8; 56]);
        hdrl_body.extend_from_slice(&riff_list(b"strl", &strl_body));
        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&riff_list(b"hdrl", &hdrl_body));
        add("avi-strf-video-trop-court", riff_chunk(b"RIFF", &riff_payload), Expected::Error(ProbeError::BoxTooShort));
    }
    {
        let mut strh = [0u8; 56];
        strh[0..4].copy_from_slice(b"vids");
        strh[20..24].copy_from_slice(&1000u32.to_le_bytes());
        strh[24..28].copy_from_slice(&1u32.to_le_bytes());
        strh[32..36].copy_from_slice(&1_000_000u32.to_le_bytes());
        let mut hdrl_body = riff_chunk(b"avih", &[0u8; 56]);
        hdrl_body.extend_from_slice(&riff_list(b"strl", &riff_chunk(b"strh", &strh)));
        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&riff_list(b"hdrl", &hdrl_body));
        add(
            "avi-duree-strh-hors-bornes",
            riff_chunk(b"RIFF", &riff_payload),
            Expected::Error(ProbeError::DurationOutOfRange),
        );
    }
    {
        let mut nested = Vec::new();
        for _ in 0..40 {
            nested = riff_list(b"JUNK", &nested);
        }
        let mut riff_payload = b"AVI ".to_vec();
        riff_payload.extend_from_slice(&riff_list(b"hdrl", &nested));
        add(
            "avi-imbrication-profonde",
            riff_chunk(b"RIFF", &riff_payload),
            Expected::Error(ProbeError::NestingTooDeep),
        );
    }
    out
}

/// Construit un chunk RIFF minimal pour les echantillons AVI du corpus et les graines de fuzzing.
pub(crate) fn riff_chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + 1);
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
    out
}

pub(crate) fn riff_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.extend_from_slice(list_type);
    payload.extend_from_slice(body);
    riff_chunk(b"LIST", &payload)
}

/// Fichier RIFF/AVI H.264 minimal valide utilise comme graine de fuzzing (`probe_seeds`).
pub fn reference_avi_file() -> Vec<u8> {
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&60u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&640u32.to_le_bytes());
    avih[36..40].copy_from_slice(&360u32.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(b"H264");
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    strh[32..36].copy_from_slice(&60u32.to_le_bytes());

    let mut strf = [0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&640i32.to_le_bytes());
    strf[8..12].copy_from_slice(&360i32.to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(b"H264");

    let mut strl_body = riff_chunk(b"strh", &strh);
    strl_body.extend_from_slice(&riff_chunk(b"strf", &strf));
    let mut hdrl_body = riff_chunk(b"avih", &avih);
    hdrl_body.extend_from_slice(&riff_list(b"strl", &strl_body));

    let mut riff_payload = b"AVI ".to_vec();
    riff_payload.extend_from_slice(&riff_list(b"hdrl", &hdrl_body));
    riff_payload.extend_from_slice(&riff_list(b"movi", &[]));
    riff_chunk(b"RIFF", &riff_payload)
}

/// Valeurs de champs de taille qui cassent les calculs : bornes, puissances de deux, 7 et 8.
pub const INTERESTING_U32: [u32; 11] =
    [0, 1, 7, 8, 15, 16, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0xFFFF_FFF8, 0x0100_0000];

/// Une mutation au hasard de `base` : 1 à 4 modifications parmi bit retourné, octet remplacé, mot de
/// 32 bits remplacé par une valeur piège, coupe, octets ajoutés, tranche dupliquée.
pub fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut bytes = base.to_vec();
    for _ in 0..=rng.below(4) {
        if bytes.is_empty() {
            bytes.push(rng.byte());
            continue;
        }
        let at = rng.below(bytes.len());
        match rng.below(6) {
            0 => bytes[at] ^= 1 << rng.below(8),
            1 => bytes[at] = rng.byte(),
            2 => {
                let value = rng.pick(&INTERESTING_U32).to_be_bytes();
                for (i, b) in value.iter().enumerate() {
                    if let Some(slot) = bytes.get_mut(at + i) {
                        *slot = *b;
                    }
                }
            }
            3 => bytes.truncate(at),
            4 => bytes.extend((0..=rng.below(40)).map(|_| rng.byte())),
            _ => {
                let end = (at + 1 + rng.below(32)).min(bytes.len());
                let slice = bytes[at..end].to_vec();
                bytes.splice(at..at, slice);
            }
        }
    }
    bytes
}

/// Écrit tout le corpus dans `dir` (un fichier par échantillon, `<nom>.mp4`) et renvoie les noms.
pub fn write_to(dir: &Path) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let mut names = Vec::new();
    for sample in samples() {
        std::fs::write(dir.join(format!("{}.mp4", sample.name)), &sample.bytes)?;
        names.push(sample.name);
    }
    Ok(names)
}
