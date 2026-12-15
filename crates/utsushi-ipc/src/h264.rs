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
    let mut bits = BitReader { data: &rbsp, pos: 0 };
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

fn has_chroma_info(profile_idc: u32) -> bool {
    matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135)
}

/// Retire les octets d'échappement `00 00 03`.
fn unescape(data: &[u8]) -> Vec<u8> {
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

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn bit(&mut self) -> Result<u32, MalformedSps> {
        let byte = self.data.get(self.pos / 8).ok_or(MalformedSps)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(u32::from(bit))
    }

    /// `count` bits (32 au plus), poids fort d'abord.
    fn u(&mut self, count: u32) -> Result<u32, MalformedSps> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }

    /// Exp-Golomb non signé, borné à 31 zéros de tête.
    fn ue(&mut self) -> Result<u32, MalformedSps> {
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
}
