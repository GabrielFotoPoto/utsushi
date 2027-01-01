//! Aides communes aux tests : générateur pseudo-aléatoire maison (SplitMix64, déterministe), exemples
//! canoniques de chaque message, trames brutes forgées à la main. Données fictives uniquement.
#![allow(dead_code)]

use utsushi_ipc::limits::*;
use utsushi_ipc::{
    AudioRingInit, ChapterInfo, Codec, ColorMatrix, Container, ErrorCode, Kind, Message, PixelFormat, PoolInit,
    ProbeInfo, Role, Rotation, Sar, SeekMode, SubtitleCue, SubtitleImageHeader, SubtitleLine, SubtitleSpan, Title,
    TrackInfo, TrackKind, VideoInfo, encode_frame,
};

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
    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    pub fn range(&mut self, low: u64, high_inclusive: u64) -> u64 {
        low + self.below(high_inclusive - low + 1)
    }

    pub fn coin(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    pub fn byte(&mut self) -> u8 {
        self.next_u64() as u8
    }

    pub fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u64) as usize]
    }
}

pub fn exemple_pool() -> PoolInit {
    PoolInit {
        epoch: 1,
        luid: 0x0000_00AB_0000_00CD,
        width: 1920,
        height: 1080,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: PixelFormat::Nv12,
        sar: None,
        rotation: Rotation::Deg0,
        handles: vec![0x204, 0x208, 0x20C, 0x210, 0x214],
        fence: 0x218,
        decoder: "MFT ZZ-TEST".to_string(),
    }
}

pub fn exemple_video() -> VideoInfo {
    VideoInfo {
        width: 1920,
        height: 1080,
        codec: Codec::H264,
        pixel_format: PixelFormat::Unknown,
        sar: None,
        rotation: Rotation::Deg0,
    }
}

pub fn titre(texte: &str) -> Title {
    Title::new(texte).expect("titre d'exemple valide")
}

/// Sonde nominale : une vidéo et une piste son titrée, un chapitre.
pub fn exemple_sonde() -> ProbeInfo {
    ProbeInfo {
        container: Container::Mp4,
        duration_ms: 10_000,
        video: Some(exemple_video()),
        tracks: vec![
            TrackInfo::basic(TrackKind::Video, None, titre("Image ZZ-TEST")),
            TrackInfo {
                kind: TrackKind::Audio,
                language: Some(*b"fra"),
                title: titre("Stéréo"),
                codec: Codec::Aac,
                channels: 2,
                sample_rate: 48_000,
                default: true,
                track_id: 0,
                forced: false,
                hearing_impaired: false,
            },
        ],
        chapters: vec![ChapterInfo { start_ms: 0, title: titre("Début") }],
    }
}

/// La sonde la plus grosse que le contrat accepte : 64 pistes et 128 chapitres, titres de 64 octets.
pub fn sonde_pleine() -> ProbeInfo {
    let plein = titre(&"é".repeat(MAX_TITLE_LEN / 2));
    ProbeInfo {
        container: Container::Mp4,
        duration_ms: MAX_DURATION_MS,
        video: Some(VideoInfo { sar: Sar::new(65535, 65535), rotation: Rotation::Deg270, ..exemple_video() }),
        tracks: (0..MAX_TRACKS).map(|_| TrackInfo::basic(TrackKind::Subtitle, Some(*b"eng"), plein.clone())).collect(),
        chapters: (0..MAX_CHAPTERS as u64).map(|i| ChapterInfo { start_ms: i * 1000, title: plein.clone() }).collect(),
    }
}

/// Un exemple valide de chaque message, dans l'ordre de `Kind::ALL`.
pub fn exemple(kind: Kind) -> Message {
    match kind {
        Kind::Hello => Message::Hello { role: Role::Main },
        Kind::Open => Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 },
        Kind::Probe => Message::Probe(exemple_sonde()),
        Kind::PoolInit => Message::PoolInit(exemple_pool()),
        Kind::FrameReady => Message::FrameReady { epoch: 1, slot: 3, fence_val: 9, pts_us: -5 },
        Kind::FrameRelease => Message::FrameRelease { epoch: 1, slot: 3, fence_val: 9 },
        Kind::Eos => Message::Eos { epoch: 1 },
        Kind::Error => Message::Error { code: ErrorCode::CorruptMedia },
        Kind::Seek => Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 90_000_000 },
        Kind::Step => Message::Step { epoch: 1 },
        Kind::Rate => Message::Rate { epoch: 1, rate_permille: 1000 },
        Kind::Stats => Message::Stats { epoch: 1 },
        Kind::StatsReply => Message::StatsReply { epoch: 1, video_bitrate_bps: 2_500_000, audio_bitrate_bps: 192_000 },
        Kind::AudioRingInit => Message::AudioRingInit(AudioRingInit {
            epoch: 1,
            handle: 0x333,
            capacity_bytes: 65_536,
            sample_rate: 48_000,
            channels: 2,
            decoder: "synth-pcm".into(),
        }),
        Kind::SelectAudioTrack => Message::SelectAudioTrack { epoch: 1, track_id: 1 },
        Kind::AudioBlockReady => Message::AudioBlockReady { epoch: 1, offset_bytes: 0, frames: 960, pts_us: 20_000 },
        Kind::AudioBlockRelease => Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 },
        Kind::OpenAudio => Message::OpenAudio { epoch: 1, file_handle: 0x1A4, start_us: 0, track_id: 2 },
        Kind::AudioTrackReply => {
            Message::AudioTrackReply { epoch: 1, track_id: 2, code: None, sample_rate: 48_000, channels: 6 }
        }
        Kind::SubtitleCues => Message::SubtitleCues {
            last: true,
            cues: vec![SubtitleCue {
                alignment: 0,
                truncated: false,
                start_ms: 1_000,
                end_ms: 2_500,
                lines: vec![SubtitleLine { spans: vec![SubtitleSpan::plain("ZZ-TEST")] }],
            }],
        },
        Kind::OpenSubtitles => Message::OpenSubtitles {
            epoch: 1,
            file_handle: 0x1A4,
            aux_handle: 0x1B8,
            track_id: 3,
            format_hint: Codec::VobSub,
        },
        Kind::SubtitleWindow => Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 30_000 },
        Kind::SubtitleImage => Message::SubtitleImage(SubtitleImageHeader {
            epoch: 1,
            start_ms: 1_000,
            end_ms: 3_000,
            x: 100,
            y: 900,
            width: 700,
            height: 80,
            canvas_width: 1920,
            canvas_height: 1080,
            palette_len: 16,
            data_len: 700 * 80 + 16 * 4,
        }),
        Kind::SubtitleImageData => Message::SubtitleImageData { epoch: 1, index: 0, bytes: vec![0xAB; 1000] },
        Kind::SubtitleWindowDone => Message::SubtitleWindowDone { epoch: 1, from_ms: 0 },
        Kind::SubtitleNextTrack => Message::SubtitleNextTrack { track_id: 4 },
        Kind::SubtitleTracksDone => Message::SubtitleTracksDone,
        Kind::MeasureAudio => Message::MeasureAudio { epoch: 1, file_handle: 42, track_id: 0 },
        Kind::AudioLoudness => Message::AudioLoudness { epoch: 1, integrated_lufs: -18.0, true_peak_dbtp: -1.2 },
    }
}

pub fn tous_les_exemples() -> Vec<Message> {
    Kind::ALL.iter().map(|k| exemple(*k)).collect()
}

/// Trame complète `[longueur][étiquette][charge]` d'un message valide.
pub fn trame(msg: &Message) -> Vec<u8> {
    let mut out = Vec::new();
    encode_frame(msg, &mut out).expect("message d'exemple valide");
    out
}

/// Trame forgée : longueur calculée sur l'étiquette et la charge données.
pub fn trame_brute(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = ((payload.len() + 1) as u32).to_le_bytes().to_vec();
    out.push(tag);
    out.extend_from_slice(payload);
    out
}

/// Octets d'une poignée de main de version `version` (forgée).
pub fn charge_hello(version: u16, role: u8) -> Vec<u8> {
    let mut p = b"UTSU".to_vec();
    p.extend_from_slice(&version.to_le_bytes());
    p.push(role);
    p
}

/// Poignée valide : 1 ..= u32::MAX - 1.
pub fn poignee_aleatoire(rng: &mut Rng) -> u64 {
    rng.range(1, u32::MAX as u64 - 1)
}

pub fn pool_aleatoire(rng: &mut Rng) -> PoolInit {
    let count = rng.range(1, MAX_POOL_SLOTS as u64) as usize;
    let mut used: Vec<u64> = Vec::new();
    let mut fresh = |rng: &mut Rng| loop {
        let h = poignee_aleatoire(rng);
        if !used.contains(&h) {
            used.push(h);
            return h;
        }
    };
    let handles: Vec<u64> = (0..count).map(|_| fresh(rng)).collect();
    let fence = fresh(rng);
    const ALPHABET: &[u8] = b"abcXYZ019 ._-()+";
    let name_len = rng.range(1, MAX_DECODER_NAME as u64) as usize;
    let decoder = (0..name_len).map(|_| rng.pick(ALPHABET) as char).collect();
    PoolInit {
        epoch: rng.next_u64() as u32,
        luid: rng.next_u64(),
        width: rng.range(1, MAX_DIMENSION as u64) as u32,
        height: rng.range(1, MAX_DIMENSION as u64) as u32,
        matrix: rng.pick(ColorMatrix::ALL),
        full_range: rng.coin(),
        pixel_format: rng.pick(&[PixelFormat::Nv12, PixelFormat::P010]),
        sar: sar_aleatoire(rng),
        rotation: rng.pick(Rotation::ALL),
        handles,
        fence,
        decoder,
    }
}

fn sar_aleatoire(rng: &mut Rng) -> Option<Sar> {
    if rng.coin() {
        return None;
    }
    loop {
        if let Some(sar) = Sar::new(rng.range(1, 4096) as u16, rng.range(1, 4096) as u16) {
            return Some(sar);
        }
    }
}

fn titre_aleatoire(rng: &mut Rng) -> Title {
    const CARACTERES: &[char] = &['a', 'Z', '9', ' ', '-', 'é', 'ß', '日', '本', '🎬', '(', ')'];
    let longueur = rng.below(40);
    let texte: String = (0..longueur).map(|_| rng.pick(CARACTERES)).collect();
    Title::sanitized(&texte)
}

pub fn sonde_aleatoire(rng: &mut Rng) -> ProbeInfo {
    let video = rng.coin().then(|| VideoInfo {
        width: rng.range(1, MAX_DIMENSION as u64) as u32,
        height: rng.range(1, MAX_DIMENSION as u64) as u32,
        codec: rng.pick(Codec::ALL),
        pixel_format: rng.pick(PixelFormat::ALL),
        sar: sar_aleatoire(rng),
        rotation: rng.pick(Rotation::ALL),
    });
    let tracks = (0..rng.below(MAX_TRACKS as u64 + 1))
        .map(|_| {
            let channels = rng.below(u64::from(MAX_AUDIO_CHANNELS) + 1) as u8;
            let sample_rate = if rng.coin() {
                0
            } else {
                rng.range(u64::from(MIN_AUDIO_SAMPLE_RATE), u64::from(MAX_AUDIO_SAMPLE_RATE)) as u32
            };
            TrackInfo {
                kind: rng.pick(TrackKind::ALL),
                language: rng
                    .coin()
                    .then(|| [b'a' + rng.below(26) as u8, b'a' + rng.below(26) as u8, b'a' + rng.below(26) as u8]),
                title: titre_aleatoire(rng),
                codec: rng.pick(Codec::ALL),
                channels,
                sample_rate,
                default: rng.coin(),
                track_id: 0,
                forced: rng.coin(),
                hearing_impaired: rng.coin(),
            }
        })
        .collect();
    let mut debut = 0;
    let chapters = (0..rng.below(MAX_CHAPTERS as u64 + 1))
        .map(|_| {
            debut += rng.below(60_000);
            ChapterInfo { start_ms: debut, title: titre_aleatoire(rng) }
        })
        .collect();
    ProbeInfo {
        container: rng.pick(Container::ALL),
        duration_ms: rng.range(0, MAX_DURATION_MS),
        video,
        tracks,
        chapters,
    }
}

/// Message valide tiré au hasard (toutes les variantes, valeurs dans les bornes).
pub fn message_aleatoire(rng: &mut Rng) -> Message {
    match rng.below(12) {
        0 => Message::Hello { role: rng.pick(Role::ALL) },
        1 => Message::Open {
            epoch: rng.next_u64() as u32,
            file_handle: poignee_aleatoire(rng),
            start_us: rng.range(0, MAX_POSITION_US as u64) as i64,
        },
        2 => Message::Probe(sonde_aleatoire(rng)),
        3 => Message::PoolInit(pool_aleatoire(rng)),
        4 => Message::FrameReady {
            epoch: rng.next_u64() as u32,
            slot: rng.below(MAX_POOL_SLOTS as u64) as u32,
            fence_val: rng.range(1, u64::MAX),
            pts_us: rng.range(0, 2 * MAX_POSITION_US as u64) as i64 - MAX_POSITION_US,
        },
        5 => Message::FrameRelease {
            epoch: rng.next_u64() as u32,
            slot: rng.below(MAX_POOL_SLOTS as u64) as u32,
            fence_val: rng.range(1, u64::MAX),
        },
        6 => Message::Eos { epoch: rng.next_u64() as u32 },
        7 => Message::Error { code: rng.pick(ErrorCode::ALL) },
        8 => Message::Seek {
            epoch: rng.next_u64() as u32,
            mode: rng.pick(SeekMode::ALL),
            target_us: rng.range(0, MAX_POSITION_US as u64) as i64,
        },
        9 => Message::Step { epoch: rng.next_u64() as u32 },
        10 => Message::Rate {
            epoch: rng.next_u64() as u32,
            rate_permille: rng.range(MIN_RATE_PERMILLE as u64, MAX_RATE_PERMILLE as u64) as u16,
        },
        _ => Message::Stats { epoch: rng.next_u64() as u32 },
    }
}
