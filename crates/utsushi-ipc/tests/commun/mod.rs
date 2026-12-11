//! Aides communes aux tests : générateur pseudo-aléatoire maison (SplitMix64, déterministe), exemples
//! canoniques de chaque message, trames brutes forgées à la main. Données fictives uniquement.
#![allow(dead_code)]

use utsushi_ipc::limits::*;
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Kind, Message, PoolInit, ProbeInfo, Role, encode_frame};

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
        handles: vec![0x204, 0x208, 0x20C, 0x210, 0x214],
        fence: 0x218,
        decoder: "MFT ZZ-TEST".to_string(),
    }
}

/// Un exemple valide de chaque message, dans l'ordre de `Kind::ALL`.
pub fn exemple(kind: Kind) -> Message {
    match kind {
        Kind::Hello => Message::Hello { role: Role::Main },
        Kind::Open => Message::Open { epoch: 1, file_handle: 0x1A4, start_us: 0 },
        Kind::Probe => {
            Message::Probe(ProbeInfo { duration_ms: 10_000, width: 1920, height: 1080, codec: Codec::H264, tracks: 1 })
        }
        Kind::PoolInit => Message::PoolInit(exemple_pool()),
        Kind::FrameReady => Message::FrameReady { epoch: 1, slot: 3, fence_val: 9, pts_us: -5 },
        Kind::FrameRelease => Message::FrameRelease { epoch: 1, slot: 3, fence_val: 9 },
        Kind::Eos => Message::Eos { epoch: 1 },
        Kind::Error => Message::Error { code: ErrorCode::CorruptMedia },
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
        handles,
        fence,
        decoder,
    }
}

/// Message valide tiré au hasard (toutes les variantes, valeurs dans les bornes).
pub fn message_aleatoire(rng: &mut Rng) -> Message {
    match rng.below(8) {
        0 => Message::Hello { role: rng.pick(Role::ALL) },
        1 => Message::Open {
            epoch: rng.next_u64() as u32,
            file_handle: poignee_aleatoire(rng),
            start_us: rng.range(0, MAX_POSITION_US as u64) as i64,
        },
        2 => {
            let (width, height) = if rng.coin() {
                (0, 0)
            } else {
                (rng.range(1, MAX_DIMENSION as u64) as u32, rng.range(1, MAX_DIMENSION as u64) as u32)
            };
            Message::Probe(ProbeInfo {
                duration_ms: rng.range(0, MAX_DURATION_MS),
                width,
                height,
                codec: rng.pick(Codec::ALL),
                tracks: rng.range(0, MAX_TRACKS as u64) as u8,
            })
        }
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
        _ => Message::Error { code: rng.pick(ErrorCode::ALL) },
    }
}
