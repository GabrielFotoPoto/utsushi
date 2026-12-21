//! Fichiers AVI H.264 synthétiques (sous-lot M.5 de `docs/LOT-MACOS.md`), générés par du code, sans média réel.
//! Compilé uniquement avec la fonctionnalité `corpus`.

use crate::corpus::{riff_chunk, riff_list};

/// Comment les images sont repérées dans le fichier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AviIndex {
    /// `idx1`, positions comptées depuis le mot `movi` (le cas courant).
    FromMovi,
    /// `idx1`, positions comptées depuis le début du fichier.
    FromFile,
    /// `idx1` dont les positions ne désignent rien.
    Wrong,
    /// `idx1` limité à ses premières images.
    Partial(usize),
    /// Index OpenDML (`indx` et un `ix##` par segment), avec un `idx1` du premier segment seulement.
    OpenDml,
    /// Aucun index.
    Missing,
}

/// Options de construction d'un AVI.
#[derive(Debug, Clone)]
pub struct SynthAviSpec {
    pub fourcc: [u8; 4],
    pub width: i32,
    pub height: i32,
    pub scale: u32,
    pub rate: u32,
    /// Ce qui suit l'en-tête d'image dans `strf`.
    pub extra: Vec<u8>,
    /// Images en Annex B, ou préfixées si `extra` est un `avcC` ; vide pour une image répétée.
    pub frames: Vec<(Vec<u8>, bool)>,
    pub index: AviIndex,
    /// Place une piste de son avant la vidéo, avec un bloc après chaque image.
    pub sound_first: bool,
    /// Range les images dans des listes `rec `.
    pub records: bool,
    /// Octets nuls ajoutés à la fin de chaque liste `rec `.
    pub record_padding: usize,
    /// Nombre d'images du premier segment ; les suivantes vont dans des segments `AVIX`.
    pub segment: Option<usize>,
}

impl Default for SynthAviSpec {
    fn default() -> Self {
        SynthAviSpec {
            fourcc: *b"H264",
            width: 640,
            height: 360,
            scale: 1,
            rate: 25,
            extra: Vec::new(),
            frames: synth_frames(12, 6),
            index: AviIndex::FromMovi,
            sound_first: false,
            records: false,
            record_padding: 0,
            segment: None,
        }
    }
}

/// Un PPS factice.
pub const PPS: [u8; 4] = [0x68, 0xEE, 0x3C, 0x80];

/// Écrit des bits, poids fort d'abord.
#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn u(mut self, value: u32, count: u32) -> Bits {
        self.0.extend((0..count).rev().map(|i| (value >> i) & 1 == 1));
        self
    }

    fn ue(self, value: u32) -> Bits {
        let len = 32 - (value + 1).leading_zeros();
        self.u(0, len - 1).u(value + 1, len)
    }

    fn bytes(mut self) -> Vec<u8> {
        self.0.push(true);
        self.0.resize(self.0.len().next_multiple_of(8), false);
        self.0.chunks(8).map(|bits| bits.iter().fold(0, |byte, bit| (byte << 1) | u8::from(*bit))).collect()
    }
}

/// Le SPS des images de [`synth_slice`] : 640 x 360, compteurs `frame_num` sur 4 bits et d'ordre sur 6 bits.
pub fn synth_sps() -> Vec<u8> {
    synth_sps_with(6)
}

/// Le même SPS, avec un compteur d'ordre sur `order_bits` bits (4 au moins).
pub fn synth_sps_with(order_bits: u32) -> Vec<u8> {
    let bits = Bits::default()
        .u(77, 8)
        .u(0, 8)
        .u(30, 8)
        .ue(0)
        .ue(0)
        .ue(0)
        .ue(order_bits - 4)
        .ue(3)
        .u(0, 1)
        .ue(39)
        .ue(22)
        .u(1, 1);
    let mut nal = vec![0x67];
    // direct_8x8, recadrage (4 lignes) absent, VUI absente.
    nal.extend(bits.u(1, 1).u(0, 1).u(0, 1).bytes());
    nal
}

/// Une tranche factice : son en-tête est lisible, son contenu non.
pub fn synth_slice(idr: bool, reference: bool, order_lsb: u32) -> Vec<u8> {
    synth_slice_with(6, idr, reference, order_lsb)
}

/// Une tranche des images de [`synth_sps_with`].
pub fn synth_slice_with(order_bits: u32, idr: bool, reference: bool, order_lsb: u32) -> Vec<u8> {
    let mut bits = Bits::default().ue(0).ue(if idr { 7 } else { 5 }).ue(0).u(0, 4);
    if idr {
        bits = bits.ue(0);
    }
    let mut nal = vec![if idr { 0x65 } else { 0x01 | u8::from(reference) << 6 }];
    nal.extend(bits.u(order_lsb & ((1 << order_bits) - 1), order_bits).u(0x5A5A, 16).bytes());
    nal
}

pub fn annexb(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|nal| [&[0, 0, 0, 1], *nal].concat()).collect()
}

/// `count` images sans image B, une image clé (avec ses paramètres) toutes les `keyframe_every`.
pub fn synth_frames(count: u32, keyframe_every: u32) -> Vec<(Vec<u8>, bool)> {
    (0..count)
        .map(|n| {
            let place = n % keyframe_every;
            let slice = synth_slice(place == 0, true, 2 * place);
            let frame = if place == 0 { annexb(&[&synth_sps(), &PPS, &slice]) } else { annexb(&[&slice]) };
            (frame, place == 0)
        })
        .collect()
}

pub fn build_synth_avi(spec: &SynthAviSpec) -> Vec<u8> {
    let count = spec.frames.len() as u32;
    let mut avih = vec![0; 56];
    avih[32..36].copy_from_slice(&spec.width.to_le_bytes());
    avih[36..40].copy_from_slice(&spec.height.to_le_bytes());

    let mut strh = vec![0; 56];
    strh[..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(&spec.fourcc);
    strh[20..24].copy_from_slice(&spec.scale.to_le_bytes());
    strh[24..28].copy_from_slice(&spec.rate.to_le_bytes());
    strh[32..36].copy_from_slice(&count.to_le_bytes());

    let mut strf = vec![0; 40];
    strf[..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&spec.width.to_le_bytes());
    strf[8..12].copy_from_slice(&spec.height.to_le_bytes());
    strf[16..20].copy_from_slice(&spec.fourcc);
    strf.extend_from_slice(&spec.extra);

    let id: &[u8; 4] = if spec.sound_first { b"01dc" } else { b"00dc" };
    let per_segment = spec.segment.unwrap_or(spec.frames.len()).max(1);
    let mut video = [riff_chunk(b"strh", &strh), riff_chunk(b"strf", &strf)].concat();
    if spec.index == AviIndex::OpenDml {
        let segments = spec.frames.chunks(per_segment).count();
        video.extend(riff_chunk(b"indx", &index_header(4, 0, segments, id, 0, 16 * segments)));
    }
    let video = riff_list(b"strl", &video);
    let mut sound = vec![0; 56];
    sound[..4].copy_from_slice(b"auds");
    let sound = riff_list(b"strl", &[riff_chunk(b"strh", &sound), riff_chunk(b"strf", &[0; 18])].concat());
    let mut header = riff_chunk(b"avih", &avih);
    if spec.sound_first {
        header.extend(sound);
    }
    header.extend(video);
    let header = riff_list(b"hdrl", &header);

    let (mut file, mut super_index): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    for (n, frames) in spec.frames.chunks(per_segment).enumerate() {
        let kind: &[u8] = if n == 0 { b"AVI " } else { b"AVIX" };
        let mut body = if n == 0 { [kind, &header].concat() } else { kind.to_vec() };
        // `RIFF`, taille, corps, `LIST`, taille : position du mot `movi`.
        let movi_at = (file.len() + 8 + body.len() + 8) as u32;
        let (mut data, mut index, mut standard) = (Vec::new(), Vec::new(), Vec::new());
        for (frame, keyframe) in frames {
            let mut chunk = riff_chunk(id, frame);
            let in_record = if spec.records { 12 } else { 0 };
            let from_movi = (4 + data.len() + in_record) as u32;
            let offset = match spec.index {
                AviIndex::FromMovi | AviIndex::Partial(_) | AviIndex::OpenDml => from_movi,
                AviIndex::FromFile => movi_at + from_movi,
                AviIndex::Wrong | AviIndex::Missing => 3,
            };
            let flags = if *keyframe { 0x10u32 } else { 0 };
            index.extend_from_slice(id);
            for field in [flags, offset, frame.len() as u32] {
                index.extend_from_slice(&field.to_le_bytes());
            }
            // Position des données, comptée depuis `movi` ; bit 31 : image non clé.
            standard.extend_from_slice(&(from_movi + 8).to_le_bytes());
            standard.extend_from_slice(&(frame.len() as u32 | if *keyframe { 0 } else { 1 << 31 }).to_le_bytes());
            if spec.sound_first {
                chunk.extend(riff_chunk(b"00wb", &[0x55; 7]));
            }
            data.extend(if spec.records {
                chunk.resize(chunk.len() + spec.record_padding, 0);
                riff_list(b"rec ", &chunk)
            } else {
                chunk
            });
        }
        if spec.index == AviIndex::OpenDml {
            let index_at = u64::from(movi_at) + 4 + data.len() as u64;
            let mut payload = index_header(2, 1, frames.len(), id, u64::from(movi_at), 0);
            payload.extend(standard);
            data.extend(riff_chunk(b"ix00", &payload));
            super_index.extend_from_slice(&index_at.to_le_bytes());
            super_index.extend_from_slice(&(payload.len() as u32 + 8).to_le_bytes());
            super_index.extend_from_slice(&(frames.len() as u32).to_le_bytes());
        }
        body.extend(riff_list(b"movi", &data));
        if let AviIndex::Partial(count) = spec.index {
            index.truncate(16 * count);
        }
        if n == 0 && spec.index != AviIndex::Missing {
            body.extend(riff_chunk(b"idx1", &index));
        }
        file.extend(riff_chunk(b"RIFF", &body));
    }
    if let Some(at) = file.windows(4).position(|window| window == b"indx") {
        let entries = at + 8 + INDEX_HEADER_LEN;
        file[entries..entries + super_index.len()].copy_from_slice(&super_index);
    }
    file
}

const INDEX_HEADER_LEN: usize = 24;

/// En-tête commun des index OpenDML, suivi de `room` octets à remplir.
fn index_header(longs: u16, kind: u8, count: usize, id: &[u8; 4], base: u64, room: usize) -> Vec<u8> {
    let mut out = longs.to_le_bytes().to_vec();
    out.extend([0, kind]);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&base.to_le_bytes());
    out.resize(INDEX_HEADER_LEN + room, 0);
    out
}
