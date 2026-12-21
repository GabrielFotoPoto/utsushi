//! Lecture bornée du SPS H.264 contenu dans un bloc `avcC` : profondeur de bits et format de chrominance.
//!
//! Partagé par la sonde (refus avant tout lancement du décodeur) et par le décodeur (refus avant le MFT). Le
//! décodeur H.264 de Media Foundation ne sort que du NV12 (8 bits, 4:2:0) : tout autre flux est refusé, d'après le
//! SPS et non d'après le profil (un High 10 qui contient du 8 bits se lit). Aucune entrée n'est de confiance : toutes
//! les lectures sont bornées et renvoient une erreur, jamais une panique.

/// Format de pixels déclaré par le SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpsFormat {
    pub chroma_format_idc: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
}

impl SpsFormat {
    /// Seul le 8 bits en 4:2:0 est décodable (NV12).
    pub fn is_nv12(self) -> bool {
        self.chroma_format_idc == 1 && self.bit_depth_luma == 8 && self.bit_depth_chroma == 8
    }

    /// Plus de 8 bits pour la luminance ou la chrominance.
    pub fn is_high_bit_depth(self) -> bool {
        self.bit_depth_luma > 8 || self.bit_depth_chroma > 8
    }
}

/// Le SPS ou le bloc `avcC` est incohérent, tronqué ou illisible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MalformedSps;

/// Un SPS décodé reste borné : il ne dépasse jamais cette taille (le bloc `avcC` entier est limité à 64 Kio).
const MAX_SPS_LEN: usize = 64 * 1024;
/// Type d'unité NAL d'un SPS.
const NAL_TYPE_SPS: u8 = 7;

/// Format de chaque SPS d'un bloc `avcC` (ISO/IEC 14496-15), dans l'ordre. Le décodeur les reçoit tous : les contrôler
/// tous évite qu'un second SPS 10 bits ou 4:2:2 passe derrière un premier SPS acceptable. Liste vide si le bloc ne
/// porte aucun SPS : le décodeur le refusera pour son propre motif.
pub fn avcc_sps_formats(avcc: &[u8]) -> Result<Vec<SpsFormat>, MalformedSps> {
    avcc_prefix_sps_formats(avcc, avcc.len()).map_err(|_| MalformedSps)
}

/// Échec de [`avcc_prefix_sps_formats`] : bloc illisible, ou SPS que le début lu ne couvre pas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixError {
    /// Bloc `avcC` ou SPS incohérent, tronqué ou illisible.
    Malformed,
    /// Un SPS commence au-delà du début lu : il n'a pas été contrôlé.
    BeyondPrefix,
}

impl From<MalformedSps> for PrefixError {
    fn from(_: MalformedSps) -> Self {
        PrefixError::Malformed
    }
}

/// Comme [`avcc_sps_formats`] quand seul le début du bloc (`prefix`) est lu : `total_len` est la taille réelle du
/// bloc `avcC`. Chaque SPS déclaré doit tenir dans `total_len` ; ses champs de format, eux, sont dans ses premiers
/// octets. Un SPS dont les octets de tête sont au-delà de `prefix` ne peut pas être contrôlé : [`PrefixError::BeyondPrefix`].
pub fn avcc_prefix_sps_formats(prefix: &[u8], total_len: usize) -> Result<Vec<SpsFormat>, PrefixError> {
    if total_len < 7 || prefix.first() != Some(&1) {
        return Err(PrefixError::Malformed);
    }
    let num_sps = usize::from(prefix.get(5).map(|b| b & 0x1F).ok_or(PrefixError::Malformed)?);
    let mut formats = Vec::with_capacity(num_sps);
    let mut pos = 6usize;
    let beyond = if prefix.len() < total_len { PrefixError::BeyondPrefix } else { PrefixError::Malformed };
    for _ in 0..num_sps {
        let len_bytes = prefix.get(pos..pos + 2).ok_or(beyond)?;
        let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        let start = pos + 2;
        let end = start.checked_add(len).ok_or(PrefixError::Malformed)?;
        if end > total_len {
            return Err(PrefixError::Malformed);
        }
        // Un SPS coupé par la fin du début lu, dont les champs de format manquent, n'a pas pu être contrôlé.
        let cut = end > prefix.len();
        let nal = prefix.get(start..end.min(prefix.len())).ok_or(beyond)?;
        match sps_format(nal) {
            Ok(format) => formats.push(format),
            Err(_) if cut => return Err(PrefixError::BeyondPrefix),
            Err(_) => return Err(PrefixError::Malformed),
        }
        pos = end;
    }
    Ok(formats)
}

/// Format d'un SPS (unité NAL complète, en-tête d'un octet compris).
pub fn sps_format(nal: &[u8]) -> Result<SpsFormat, MalformedSps> {
    if nal.len() > MAX_SPS_LEN {
        return Err(MalformedSps);
    }
    let header = *nal.first().ok_or(MalformedSps)?;
    if header & 0x80 != 0 || header & 0x1F != NAL_TYPE_SPS {
        return Err(MalformedSps);
    }
    let rbsp = unescape(nal.get(1..).ok_or(MalformedSps)?);
    let mut bits = BitReader::new(&rbsp);
    let profile_idc = bits.u(8)?;
    let (chroma_format_idc, bit_depth_luma, bit_depth_chroma) = if has_chroma_info(profile_idc) {
        bits.u(16)?; // contraintes et niveau
        bits.ue()?; // seq_parameter_set_id
        let chroma = bits.ue()?;
        if chroma > 3 {
            return Err(MalformedSps);
        }
        if chroma == 3 {
            bits.u(1)?; // separate_colour_plane_flag
        }
        let luma = bits.ue()?;
        let chroma_depth = bits.ue()?;
        // bit_depth_minus8 va de 0 à 6 (ISO/IEC 14496-10).
        if luma > 6 || chroma_depth > 6 {
            return Err(MalformedSps);
        }
        (chroma as u8, 8 + luma as u8, 8 + chroma_depth as u8)
    } else {
        // Les profils sans ces champs sont en 4:2:0, 8 bits.
        (1, 8, 8)
    };
    Ok(SpsFormat { chroma_format_idc, bit_depth_luma, bit_depth_chroma })
}

/// Ce qu'il faut savoir du SPS pour lire le compteur d'ordre d'affichage d'une image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureOrder {
    frame_num_bits: u32,
    /// `None` : l'ordre n'est pas écrit dans les images (types 1 et 2).
    lsb_bits: Option<u32>,
    separate_planes: bool,
    frames_only: bool,
}

impl PictureOrder {
    /// Le flux n'a-t-il que des images complètes, sans trames entrelacées ?
    pub fn is_frames_only(&self) -> bool {
        self.frames_only
    }

    /// Le compteur repart de 0 après cette valeur.
    pub fn lsb_range(&self) -> i64 {
        1 << self.lsb_bits.unwrap_or(0)
    }
}

/// Lit dans un SPS (unité NAL complète) comment l'ordre d'affichage est codé.
pub fn picture_order(nal: &[u8]) -> Result<PictureOrder, MalformedSps> {
    sps_format(nal)?;
    let rbsp = unescape(nal.get(1..).ok_or(MalformedSps)?);
    let mut bits = BitReader::new(&rbsp);
    let SequenceStart { separate_planes, frame_num_bits, .. } = sequence_start(&mut bits)?;
    if bits.ue()? != 0 {
        return Ok(PictureOrder { frame_num_bits, lsb_bits: None, separate_planes, frames_only: true });
    }
    let lsb_bits = Some(field_bits(bits.ue()?)?);
    bits.ue()?; // max_num_ref_frames
    bits.u(1)?; // gaps_in_frame_num_value_allowed_flag
    bits.ue()?; // largeur
    bits.ue()?; // hauteur
    let frames_only = bits.u(1)? == 1;
    Ok(PictureOrder { frame_num_bits, lsb_bits, separate_planes, frames_only })
}

/// Champs d'un SPS jusqu'à `log2_max_frame_num_minus4` compris.
struct SequenceStart {
    profile_idc: u32,
    /// Un octet de contraintes, puis `level_idc`.
    level: u32,
    separate_planes: bool,
    frame_num_bits: u32,
}

fn sequence_start(bits: &mut BitReader<'_>) -> Result<SequenceStart, MalformedSps> {
    let profile_idc = bits.u(8)?;
    let level = bits.u(16)?;
    bits.ue()?;
    let mut separate_planes = false;
    if has_chroma_info(profile_idc) {
        let chroma = bits.ue()?;
        separate_planes = chroma == 3 && bits.u(1)? == 1;
        bits.ue()?;
        bits.ue()?;
        bits.u(1)?; // qpprime_y_zero_transform_bypass_flag
        if bits.u(1)? == 1 {
            for list in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.u(1)? == 1 {
                    skip_scaling_list(bits, if list < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    Ok(SequenceStart { profile_idc, level, separate_planes, frame_num_bits: field_bits(bits.ue()?)? })
}

fn field_bits(minus4: u32) -> Result<u32, MalformedSps> {
    if minus4 <= 12 { Ok(minus4 + 4) } else { Err(MalformedSps) }
}

/// Images de référence au plus, donc images à retenir au plus (H.264 A.3.1).
pub const MAX_REORDER: usize = 16;

/// Nombre d'images décodées à retenir pour les rendre dans l'ordre d'affichage, d'après un SPS (unité NAL complète) :
/// ce que le flux déclare, sinon la plus grande valeur que son niveau permet.
pub fn reorder_depth(nal: &[u8]) -> Result<usize, MalformedSps> {
    sps_format(nal)?;
    let rbsp = unescape(nal.get(1..).ok_or(MalformedSps)?);
    let mut bits = BitReader::new(&rbsp);
    let start = sequence_start(&mut bits)?;
    match bits.ue()? {
        0 => drop(bits.ue()?),
        1 => {
            bits.u(1)?;
            bits.ue()?; // Exp-Golomb signés : même longueur que non signés.
            bits.ue()?;
            for _ in 0..bits.ue()?.min(255) {
                bits.ue()?;
            }
        }
        // Type 2 : l'ordre d'affichage est celui du décodage.
        2 => return Ok(0),
        _ => return Err(MalformedSps),
    }
    bits.ue()?; // max_num_ref_frames
    bits.u(1)?; // gaps_in_frame_num_value_allowed_flag
    let width = u64::from(bits.ue()?) + 1;
    let height = u64::from(bits.ue()?) + 1;
    let frames_only = bits.u(1)?;
    if frames_only == 0 {
        bits.u(1)?; // mb_adaptive_frame_field_flag
    }
    bits.u(1)?; // direct_8x8_inference_flag
    if bits.u(1)? == 1 {
        for _ in 0..4 {
            bits.ue()?; // recadrage
        }
    }
    // Des informations d'affichage illisibles n'empêchent pas de décoder.
    if bits.u(1)? == 1
        && let Ok(Some(declared)) = declared_reorder_depth(&mut bits)
    {
        return Ok(usize::try_from(declared).map_or(MAX_REORDER, |declared| declared.min(MAX_REORDER)));
    }
    if start.profile_idc == 66 {
        return Ok(0); // Baseline : aucune image B.
    }
    let macroblocks = width.saturating_mul(height).saturating_mul(u64::from(2 - frames_only));
    let depth = max_dpb_macroblocks(start.level & 0xFF) / macroblocks.max(1);
    Ok(usize::try_from(depth).map_or(MAX_REORDER, |depth| depth.min(MAX_REORDER)))
}

/// `max_num_reorder_frames` des informations d'affichage (VUI, H.264 E.1.1), s'il est écrit.
fn declared_reorder_depth(bits: &mut BitReader<'_>) -> Result<Option<u32>, MalformedSps> {
    if bits.u(1)? == 1 && bits.u(8)? == 255 {
        bits.u(32)?; // proportions des pixels
    }
    if bits.u(1)? == 1 {
        bits.u(1)?; // surbalayage
    }
    if bits.u(1)? == 1 {
        bits.u(4)?; // format et plage
        if bits.u(1)? == 1 {
            bits.u(24)?; // couleurs
        }
    }
    if bits.u(1)? == 1 {
        bits.ue()?; // position de la chrominance
        bits.ue()?;
    }
    if bits.u(1)? == 1 {
        bits.u(32)?; // cadence
        bits.u(32)?;
        bits.u(1)?;
    }
    let mut has_hrd = false;
    for _ in 0..2 {
        if bits.u(1)? == 1 {
            has_hrd = true;
            let buffers = bits.ue()?.min(31) + 1;
            bits.u(8)?;
            for _ in 0..buffers {
                bits.ue()?;
                bits.ue()?;
                bits.u(1)?;
            }
            bits.u(20)?;
        }
    }
    if has_hrd {
        bits.u(1)?;
    }
    bits.u(1)?; // pic_struct_present_flag
    if bits.u(1)? == 0 {
        return Ok(None);
    }
    bits.u(1)?;
    for _ in 0..4 {
        bits.ue()?;
    }
    bits.ue().map(Some)
}

/// `MaxDpbMbs` (H.264 tableau A-1) ; niveau inconnu : sans limite.
fn max_dpb_macroblocks(level_idc: u32) -> u64 {
    match level_idc {
        9 | 10 => 396,
        11 => 900,
        12 | 13 | 20 => 2_376,
        21 => 4_752,
        22 | 30 => 8_100,
        31 => 18_000,
        32 => 20_480,
        40 | 41 => 32_768,
        42 => 34_816,
        50 => 110_400,
        51 | 52 => 184_320,
        60..=62 => 696_320,
        _ => u64::MAX,
    }
}

fn skip_scaling_list(bits: &mut BitReader<'_>, size: u32) -> Result<(), MalformedSps> {
    let (mut last, mut next) = (8i64, 8i64);
    for _ in 0..size {
        if next != 0 {
            let code = i64::from(bits.ue()?);
            let delta = if code % 2 == 0 { -(code / 2) } else { code / 2 + 1 };
            next = (last + delta).rem_euclid(256);
        }
        if next != 0 {
            last = next;
        }
    }
    Ok(())
}

/// `pic_order_cnt_lsb` d'une tranche (unité NAL de type 1 ou 5), ou `None` si le flux ne l'écrit pas.
pub fn slice_order_lsb(nal: &[u8], order: &PictureOrder) -> Result<Option<u32>, MalformedSps> {
    let Some(lsb_bits) = order.lsb_bits else { return Ok(None) };
    let header = *nal.first().ok_or(MalformedSps)?;
    // L'en-tête lu ici tient dans ses premiers octets, échappements compris.
    let rbsp = unescape(nal.get(1..nal.len().min(64)).ok_or(MalformedSps)?);
    let mut bits = BitReader::new(&rbsp);
    bits.ue()?; // first_mb_in_slice
    bits.ue()?; // slice_type
    bits.ue()?; // pic_parameter_set_id
    if order.separate_planes {
        bits.u(2)?;
    }
    bits.u(order.frame_num_bits)?;
    if !order.frames_only && bits.u(1)? == 1 {
        bits.u(1)?; // bottom_field_flag
    }
    if header & 0x1F == 5 {
        bits.ue()?; // idr_pic_id
    }
    bits.u(lsb_bits).map(Some)
}

fn has_chroma_info(profile_idc: u32) -> bool {
    matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135)
}

/// Retire les octets d'échappement `00 00 03`.
pub(crate) fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0usize;
    for &byte in data {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader { data, pos: 0 }
    }

    fn bit(&mut self) -> Result<u32, MalformedSps> {
        let byte = self.data.get(self.pos / 8).ok_or(MalformedSps)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(u32::from(bit))
    }

    /// `count` bits (32 au plus), poids fort d'abord.
    pub(crate) fn u(&mut self, count: u32) -> Result<u32, MalformedSps> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }

    /// Exp-Golomb non signé, borné à 31 zéros de tête.
    pub(crate) fn ue(&mut self) -> Result<u32, MalformedSps> {
        let mut zeros = 0u32;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(MalformedSps);
            }
        }
        let suffix = self.u(zeros)?;
        Ok(((1u32 << zeros) - 1).saturating_add(suffix))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écrit des bits, puis complète à l'octet (SPS fictifs de test).
    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn u(mut self, value: u32, count: u32) -> Bits {
            (0..count).rev().for_each(|i| self.0.push((value >> i) & 1 == 1));
            self
        }
        fn ue(self, value: u32) -> Bits {
            let v = value + 1;
            let len = 32 - v.leading_zeros();
            self.u(0, len - 1).u(v, len)
        }
        fn bytes(self) -> Vec<u8> {
            let mut bits = self.0;
            bits.push(true);
            while !bits.len().is_multiple_of(8) {
                bits.push(false);
            }
            bits.chunks(8).map(|c| c.iter().fold(0u8, |a, b| (a << 1) | u8::from(*b))).collect()
        }
    }

    fn sps(profile: u32, chroma: u32, luma_minus8: u32, chroma_minus8: u32) -> Vec<u8> {
        let mut bits = Bits::default().u(profile, 8).u(0, 8).u(40, 8).ue(0);
        if has_chroma_info(profile) {
            bits = bits.ue(chroma);
            if chroma == 3 {
                bits = bits.u(0, 1);
            }
            bits = bits.ue(luma_minus8).ue(chroma_minus8);
        }
        let mut nal = vec![0x67];
        nal.extend(bits.ue(4).bytes());
        nal
    }

    /// Premier SPS seulement (comportement historique, pour les tests de format simples).
    fn first_sps_format(avcc: &[u8]) -> Result<Option<SpsFormat>, MalformedSps> {
        avcc_sps_formats(avcc).map(|formats| formats.first().copied())
    }

    fn avcc(sps: &[u8]) -> Vec<u8> {
        let mut data = vec![1, sps[1], 0, 40, 0xFF, 0xE1];
        data.extend((sps.len() as u16).to_be_bytes());
        data.extend(sps);
        data.extend([1, 0, 4, 0x68, 0xCE, 0x3C, 0x80]);
        data
    }

    #[test]
    fn given_high_profile_8_bit_420_then_nv12() {
        let format = first_sps_format(&avcc(&sps(100, 1, 0, 0))).expect("lisible").expect("sps");
        assert!(format.is_nv12());
    }

    #[test]
    fn given_high10_with_10_bit_then_high_bit_depth() {
        let format = first_sps_format(&avcc(&sps(110, 1, 2, 2))).expect("lisible").expect("sps");
        assert_eq!((format.bit_depth_luma, format.bit_depth_chroma), (10, 10));
        assert!(format.is_high_bit_depth() && !format.is_nv12());
    }

    #[test]
    fn given_high10_profile_with_8_bit_content_then_still_nv12() {
        let format = first_sps_format(&avcc(&sps(110, 1, 0, 0))).expect("lisible").expect("sps");
        assert!(format.is_nv12(), "le profil seul ne décide pas");
    }

    #[test]
    fn given_high422_then_chroma_422_in_8_and_10_bit() {
        let eight = first_sps_format(&avcc(&sps(122, 2, 0, 0))).expect("lisible").expect("sps");
        assert_eq!((eight.chroma_format_idc, eight.is_high_bit_depth(), eight.is_nv12()), (2, false, false));
        let ten = first_sps_format(&avcc(&sps(122, 2, 2, 2))).expect("lisible").expect("sps");
        assert!(ten.is_high_bit_depth());
    }

    #[test]
    fn given_baseline_then_nv12_without_chroma_fields() {
        let format = first_sps_format(&avcc(&sps(66, 0, 0, 0))).expect("lisible").expect("sps");
        assert!(format.is_nv12());
    }

    #[test]
    fn given_emulation_prevention_bytes_then_still_read() {
        // 4:4:4 (idc 3) avec un SPS dont le niveau vaut 0 : "00 00" puis octet suivant échappé.
        let mut nal = vec![0x67, 244, 0, 0, 3, 0x01];
        nal.extend(Bits::default().ue(0).ue(3).u(0, 1).ue(0).ue(0).bytes());
        let format = sps_format(&nal);
        assert!(format.is_ok());
    }

    #[test]
    fn given_no_sps_then_none() {
        assert_eq!(first_sps_format(&[1, 100, 0, 40, 0xFF, 0xE0, 0]), Ok(None));
    }

    #[test]
    fn given_truncated_or_inconsistent_data_then_malformed_without_panic() {
        let good = avcc(&sps(110, 1, 2, 2));
        for cut in 0..good.len() {
            let _ = first_sps_format(&good[..cut]);
        }
        assert_eq!(first_sps_format(&good[..9]), Err(MalformedSps));
        assert_eq!(first_sps_format(&[2, 100, 0, 40, 0xFF, 0xE1, 0, 1, 0x67]), Err(MalformedSps));
        // Longueur de SPS déclarée plus grande que le bloc.
        assert_eq!(first_sps_format(&[1, 100, 0, 40, 0xFF, 0xE1, 0xFF, 0xFF, 0x67]), Err(MalformedSps));
        // Type de NAL qui n'est pas un SPS.
        assert_eq!(first_sps_format(&[1, 100, 0, 40, 0xFF, 0xE1, 0, 4, 0x68, 100, 0, 40]), Err(MalformedSps));
        // chroma_format_idc 4 et profondeur 15 bits : hors norme.
        assert_eq!(sps_format(&sps(100, 4, 0, 0)), Err(MalformedSps));
        assert_eq!(sps_format(&sps(100, 1, 7, 0)), Err(MalformedSps));
        // Exp-Golomb sans bit à 1.
        assert_eq!(sps_format(&[0x67, 100, 0, 40, 0, 0, 0, 0, 0, 0]), Err(MalformedSps));
    }

    fn avcc_with(sps_list: &[Vec<u8>]) -> Vec<u8> {
        let mut data = vec![1, sps_list[0][1], 0, 40, 0xFF, 0xE0 | sps_list.len() as u8];
        for sps in sps_list {
            data.extend((sps.len() as u16).to_be_bytes());
            data.extend(sps);
        }
        data.extend([1, 0, 4, 0x68, 0xCE, 0x3C, 0x80]);
        data
    }

    #[test]
    fn given_two_sps_then_each_one_is_read_in_order() {
        let data = avcc_with(&[sps(100, 1, 0, 0), sps(110, 1, 2, 2), sps(122, 2, 0, 0)]);
        let formats = avcc_sps_formats(&data).expect("lisible");
        assert_eq!(formats.len(), 3);
        assert!(formats[0].is_nv12());
        assert!(formats[1].is_high_bit_depth());
        assert_eq!(formats[2].chroma_format_idc, 2);
    }

    #[test]
    fn given_a_second_sps_beyond_the_prefix_or_the_block_then_malformed() {
        let data = avcc_with(&[sps(100, 1, 0, 0), sps(110, 1, 2, 2)]);
        let first_end = 8 + usize::from(data[7]);
        // Préfixe qui s'arrête avant le second SPS : non contrôlable, refusé.
        assert_eq!(avcc_prefix_sps_formats(&data[..first_end + 1], data.len()), Err(PrefixError::BeyondPrefix));
        // Second SPS annoncé plus long que le bloc.
        let mut short = data.clone();
        short[first_end] = 0xFF;
        short[first_end + 1] = 0xFF;
        assert_eq!(avcc_sps_formats(&short), Err(MalformedSps));
    }

    fn order_sps(profile: u32, scaling: bool, poc_type: u32, frames_only: u32) -> Vec<u8> {
        let mut bits = Bits::default().u(profile, 8).u(0, 8).u(40, 8).ue(0);
        if has_chroma_info(profile) {
            bits = bits.ue(1).ue(0).ue(0).u(0, 1).u(u32::from(scaling), 1);
            if scaling {
                // Première liste : un pas de -8 (code 16) la termine. Les sept autres sont absentes.
                bits = bits.u(1, 1).ue(16).u(0, 7);
            }
        }
        bits = bits.ue(1).ue(poc_type);
        if poc_type == 0 {
            bits = bits.ue(2);
        }
        let mut nal = vec![0x67];
        nal.extend(bits.ue(3).u(0, 1).ue(39).ue(22).u(frames_only, 1).bytes());
        nal
    }

    #[test]
    fn picture_order_is_read_with_and_without_scaling_lists() {
        let expected = PictureOrder { frame_num_bits: 5, lsb_bits: Some(6), separate_planes: false, frames_only: true };
        for (profile, scaling) in [(66, false), (100, false), (100, true)] {
            assert_eq!(picture_order(&order_sps(profile, scaling, 0, 1)), Ok(expected), "{profile} {scaling}");
        }
        assert_eq!(expected.lsb_range(), 64);
        assert_eq!(picture_order(&order_sps(66, false, 2, 1)).map(|order| order.lsb_bits), Ok(None));
        let sps = order_sps(100, true, 0, 1);
        for len in 0..sps.len() - 1 {
            assert!(picture_order(&sps[..len]).is_err(), "{len} octets");
        }
    }

    #[test]
    fn slice_order_is_read_for_every_kind_of_slice() {
        let slice = |header: u8, bits: Bits| [&[header][..], &bits.bytes()].concat();
        let start = || Bits::default().ue(0).ue(7).ue(0).u(9, 5);
        let frames = picture_order(&order_sps(66, false, 0, 1)).unwrap();
        assert_eq!(slice_order_lsb(&slice(0x41, start().u(42, 6)), &frames), Ok(Some(42)));
        assert_eq!(slice_order_lsb(&slice(0x65, start().ue(3).u(42, 6)), &frames), Ok(Some(42)));
        let fields = picture_order(&order_sps(66, false, 0, 0)).unwrap();
        assert_eq!(slice_order_lsb(&slice(0x41, start().u(0, 1).u(42, 6)), &fields), Ok(Some(42)));
        assert_eq!(slice_order_lsb(&slice(0x41, start().u(3, 2).u(42, 6)), &fields), Ok(Some(42)));
        let unwritten = picture_order(&order_sps(66, false, 2, 1)).unwrap();
        assert_eq!(slice_order_lsb(&[0x41], &unwritten), Ok(None));
        assert!(slice_order_lsb(&[], &frames).is_err() && slice_order_lsb(&[0x41], &frames).is_err());
    }

    /// SPS Main 1920 x 1088 au niveau donné ; `reorder` : valeur déclarée dans les informations d'affichage.
    fn full_sps(profile: u32, level: u32, order_type: u32, reorder: Option<u32>) -> Vec<u8> {
        let mut bits = Bits::default().u(profile, 8).u(0, 8).u(level, 8).ue(0).ue(0).ue(order_type);
        if order_type == 0 {
            bits = bits.ue(2);
        }
        bits = bits.ue(4).u(0, 1).ue(119).ue(67).u(1, 1).u(1, 1).u(0, 1).u(1, 1);
        // Proportions étendues, plage et couleurs, cadence, un tampon HRD.
        bits = bits.u(1, 1).u(255, 8).u(0x0001_0001, 32).u(0, 1).u(1, 1).u(5, 4).u(1, 1).u(0x010101, 24).u(0, 1);
        bits = bits.u(1, 1).u(1, 32).u(50, 32).u(1, 1).u(1, 1).ue(0).u(0, 8).ue(9).ue(9).u(0, 1).u(0, 20).u(0, 1);
        bits = bits.u(0, 1).u(1, 1).u(u32::from(reorder.is_some()), 1);
        if let Some(reorder) = reorder {
            bits = bits.u(1, 1).ue(0).ue(0).ue(9).ue(9).ue(reorder).ue(4);
        }
        // Échappement `00 00 03`, comme un vrai encodeur.
        let mut nal = vec![0x67];
        for byte in bits.bytes() {
            if nal.ends_with(&[0, 0]) && byte <= 3 {
                nal.push(3);
            }
            nal.push(byte);
        }
        nal
    }

    #[test]
    fn the_reorder_depth_is_the_declared_one_or_the_most_the_level_allows() {
        assert_eq!(reorder_depth(&full_sps(77, 40, 0, Some(2))), Ok(2));
        assert_eq!(reorder_depth(&full_sps(77, 40, 0, Some(0))), Ok(0));
        assert_eq!(reorder_depth(&full_sps(77, 40, 0, Some(900))), Ok(MAX_REORDER));
        // 1920 x 1088 : 8 160 macroblocs, 32 768 au niveau 4.
        assert_eq!(reorder_depth(&full_sps(77, 40, 0, None)), Ok(4));
        assert_eq!(reorder_depth(&full_sps(77, 51, 0, None)), Ok(MAX_REORDER));
        assert_eq!(reorder_depth(&full_sps(66, 40, 0, None)), Ok(0));
        assert_eq!(reorder_depth(&full_sps(77, 40, 2, None)), Ok(0));
    }

    #[test]
    fn a_truncated_sps_gives_a_depth_or_an_error_but_no_panic() {
        let sps = full_sps(77, 40, 0, Some(2));
        assert_eq!(reorder_depth(&sps[..4]), Err(MalformedSps));
        for cut in 0..sps.len() {
            assert!(reorder_depth(&sps[..cut]).is_ok_and(|depth| depth <= MAX_REORDER) || cut < 12, "{cut}");
        }
    }
}
