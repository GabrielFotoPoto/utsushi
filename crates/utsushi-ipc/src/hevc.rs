//! Lecture bornée de l'en-tête `hvcC` (HEVC, ISO/IEC 14496-15) : profondeur de bits et chrominance.
//!
//! Partagé par la sonde (refus avant tout lancement du décodeur) et par le décodeur (refus avant le MFT). Le
//! décodeur HEVC matériel de Media Foundation sort du NV12 (8 bits, 4:2:0) ou du P010 (Main 10, 4:2:0) : lire les
//! champs de profondeur et de chrominance de l'en-tête permet de choisir le format du pool et de refuser un 12 bits,
//! un 4:2:2 ou un 4:4:4 avant de créer le décodeur. Aucune entrée n'est de confiance : toutes les lectures sont
//! bornées et renvoient une erreur, jamais une panique.

use crate::h264::{BitReader, MAX_REORDER, MalformedSps, unescape};

/// Format de pixels déclaré par l'en-tête `hvcC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HvccFormat {
    pub chroma_format_idc: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
}

impl HvccFormat {
    /// Seul le 8 bits en 4:2:0 est décodable en NV12.
    pub fn is_nv12(self) -> bool {
        self.chroma_format_idc == 1 && self.bit_depth_luma == 8 && self.bit_depth_chroma == 8
    }

    /// Main 10 en 4:2:0 : décodable en P010 (lot A).
    pub fn is_main10_420(self) -> bool {
        self.chroma_format_idc == 1 && self.bit_depth_luma == 10 && self.bit_depth_chroma == 10
    }

    /// Plus de 8 bits pour la luminance ou la chrominance.
    pub fn is_high_bit_depth(self) -> bool {
        self.bit_depth_luma > 8 || self.bit_depth_chroma > 8
    }
}

/// L'en-tête `hvcC` est incohérent, tronqué ou illisible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MalformedHvcc;

/// Taille minimale de l'en-tête `hvcC` avant les tableaux de paramètres (ISO/IEC 14496-15, 8.3.3.1).
pub const HVCC_HEADER_LEN: usize = 23;
/// Taille maximale d'un bloc `CodecPrivate` (`hvcC`), comme dans le contrat de paquets.
pub const MAX_HVCC_LEN: usize = 64 * 1024;

/// Lit le format de pixels d'un bloc `hvcC` complet : vérifie l'en-tête et la structure bornée des tableaux.
pub fn hvcc_format(hvcc: &[u8]) -> Result<HvccFormat, MalformedHvcc> {
    let format = hvcc_header_format(hvcc)?;
    let num_arrays = usize::from(*hvcc.get(22).ok_or(MalformedHvcc)?);
    let mut pos = HVCC_HEADER_LEN;
    for _ in 0..num_arrays {
        let _array_header = *hvcc.get(pos).ok_or(MalformedHvcc)?;
        pos = pos.checked_add(1).ok_or(MalformedHvcc)?;
        let count_bytes = hvcc.get(pos..pos + 2).ok_or(MalformedHvcc)?;
        let num_nalus = usize::from(u16::from_be_bytes([count_bytes[0], count_bytes[1]]));
        pos = pos.checked_add(2).ok_or(MalformedHvcc)?;
        for _ in 0..num_nalus {
            let len_bytes = hvcc.get(pos..pos + 2).ok_or(MalformedHvcc)?;
            let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
            pos = pos.checked_add(2).ok_or(MalformedHvcc)?;
            let end = pos.checked_add(len).ok_or(MalformedHvcc)?;
            if end > hvcc.len() {
                return Err(MalformedHvcc);
            }
            pos = end;
        }
    }
    Ok(format)
}

/// Lit le format de pixels depuis les 23 premiers octets d'un `hvcC` dont la taille réelle est `total_len` : pour un
/// MP4 ou un MOV, la sonde ne lit que l'en-tête et ne parcourt pas les tableaux, qui peuvent suivre.
pub fn hvcc_prefix_format(prefix: &[u8], total_len: usize) -> Result<HvccFormat, MalformedHvcc> {
    if !(HVCC_HEADER_LEN..=MAX_HVCC_LEN).contains(&total_len) || prefix.len() > total_len {
        return Err(MalformedHvcc);
    }
    hvcc_header_format(prefix)
}

fn hvcc_header_format(hvcc: &[u8]) -> Result<HvccFormat, MalformedHvcc> {
    if hvcc.len() < HVCC_HEADER_LEN || hvcc.len() > MAX_HVCC_LEN {
        return Err(MalformedHvcc);
    }
    if hvcc.first().copied() != Some(1) {
        return Err(MalformedHvcc);
    }
    // lengthSizeMinusOne = 2 est réservé (H.265, ISO/IEC 14496-15).
    if hvcc.get(21).copied().ok_or(MalformedHvcc)? & 0x03 == 2 {
        return Err(MalformedHvcc);
    }
    let chroma_format_idc = hvcc.get(16).copied().ok_or(MalformedHvcc)? & 0x03;
    let bit_depth_luma = 8 + (hvcc.get(17).copied().ok_or(MalformedHvcc)? & 0x07);
    let bit_depth_chroma = 8 + (hvcc.get(18).copied().ok_or(MalformedHvcc)? & 0x07);
    Ok(HvccFormat { chroma_format_idc, bit_depth_luma, bit_depth_chroma })
}

/// `sps_seq_parameter_set_id` d'un SPS (unité NAL complète).
pub fn sps_id(sps: &[u8]) -> Result<u32, MalformedSps> {
    let rbsp = sps_body(sps)?;
    let mut bits = BitReader::new(&rbsp);
    skip_to_sps_id(&mut bits)?;
    bits.ue()
}

fn sps_body(sps: &[u8]) -> Result<Vec<u8>, MalformedSps> {
    if sps.len() > MAX_HVCC_LEN || sps.first().is_none_or(|header| (header >> 1) & 0x3F != 33) {
        return Err(MalformedSps);
    }
    Ok(unescape(sps.get(2..).ok_or(MalformedSps)?))
}

/// Passe les profils et niveaux ; rend `sps_max_sub_layers_minus1`.
fn skip_to_sps_id(bits: &mut BitReader<'_>) -> Result<u32, MalformedSps> {
    bits.u(4)?;
    let layers = bits.u(3)?; // sps_max_sub_layers_minus1
    if layers > 6 {
        return Err(MalformedSps);
    }
    bits.u(1)?;
    let profile = |bits: &mut BitReader<'_>| [32, 32, 24].iter().try_for_each(|count| bits.u(*count).map(drop));
    profile(bits)?;
    bits.u(8)?; // niveau
    let mut present = Vec::new();
    for _ in 0..layers {
        present.push((bits.u(1)? == 1, bits.u(1)? == 1));
    }
    if layers > 0 {
        bits.u(2 * (8 - layers))?;
    }
    for (has_profile, has_level) in present {
        if has_profile {
            profile(bits)?;
        }
        if has_level {
            bits.u(8)?;
        }
    }
    Ok(layers)
}

/// Nombre d'images décodées à retenir pour les rendre dans l'ordre d'affichage, d'après un SPS (unité NAL complète) :
/// `sps_max_num_reorder_pics` de la plus haute couche temporelle (H.265 7.3.2.2).
pub fn reorder_depth(sps: &[u8]) -> Result<usize, MalformedSps> {
    let rbsp = sps_body(sps)?;
    let mut bits = BitReader::new(&rbsp);
    let layers = skip_to_sps_id(&mut bits)?;
    bits.ue()?; // sps_seq_parameter_set_id
    if bits.ue()? == 3 {
        bits.u(1)?;
    }
    bits.ue()?; // largeur
    bits.ue()?; // hauteur
    if bits.u(1)? == 1 {
        for _ in 0..4 {
            bits.ue()?; // recadrage
        }
    }
    bits.ue()?; // profondeurs de bits
    bits.ue()?;
    bits.ue()?; // log2_max_pic_order_cnt_lsb_minus4
    let described = if bits.u(1)? == 1 { layers + 1 } else { 1 };
    let mut reorder = 0;
    for _ in 0..described {
        bits.ue()?;
        reorder = bits.ue()?;
        bits.ue()?;
    }
    Ok(usize::try_from(reorder).map_or(MAX_REORDER, |reorder| reorder.min(MAX_REORDER)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hvcc(chroma: u8, luma_minus8: u8, chroma_minus8: u8) -> Vec<u8> {
        let mut out = vec![0u8; HVCC_HEADER_LEN];
        out[0] = 1;
        out[16] = 0xFC | (chroma & 0x03);
        out[17] = 0xF8 | (luma_minus8 & 0x07);
        out[18] = 0xF8 | (chroma_minus8 & 0x07);
        out[21] = 0x0F;
        out
    }

    #[test]
    fn given_main_10_420_when_read_then_high_bit_depth_and_main10_420() {
        let format = hvcc_format(&hvcc(1, 2, 2)).expect("hvcC lisible");
        assert_eq!(format, HvccFormat { chroma_format_idc: 1, bit_depth_luma: 10, bit_depth_chroma: 10 });
        assert!(format.is_high_bit_depth());
        assert!(format.is_main10_420());
        assert!(!format.is_nv12());
        assert!(!hvcc_format(&hvcc(1, 4, 4)).expect("12 bits").is_main10_420());
        assert!(!hvcc_format(&hvcc(2, 2, 2)).expect("4:2:2 10 bits").is_main10_420());
        assert!(!hvcc_format(&hvcc(3, 2, 2)).expect("4:4:4 10 bits").is_main10_420());
        assert!(!hvcc_format(&hvcc(1, 2, 0)).expect("asymetrique").is_main10_420());
    }

    #[test]
    fn given_8_bit_420_when_read_then_nv12() {
        let format = hvcc_format(&hvcc(1, 0, 0)).expect("hvcC lisible");
        assert_eq!((format.bit_depth_luma, format.bit_depth_chroma), (8, 8));
        assert!(format.is_nv12());
        assert!(!format.is_high_bit_depth());
    }

    #[test]
    fn given_422_or_444_when_read_then_chroma_is_reported() {
        assert_eq!(hvcc_format(&hvcc(2, 0, 0)).expect("hvcC lisible").chroma_format_idc, 2);
        assert_eq!(hvcc_format(&hvcc(3, 0, 0)).expect("hvcC lisible").chroma_format_idc, 3);
        assert!(!hvcc_format(&hvcc(2, 0, 0)).expect("hvcC lisible").is_nv12());
    }

    #[test]
    fn given_invalid_header_or_arrays_when_read_then_malformed() {
        let mut short = hvcc(1, 2, 2);
        short.truncate(22);
        assert_eq!(hvcc_format(&short), Err(MalformedHvcc));
        assert_eq!(hvcc_format(&[]), Err(MalformedHvcc));
        let mut version = hvcc(1, 2, 2);
        version[0] = 2;
        assert_eq!(hvcc_format(&version), Err(MalformedHvcc));
        let mut reserved_length = hvcc(1, 2, 2);
        reserved_length[21] = (reserved_length[21] & !0x03) | 2;
        assert_eq!(hvcc_format(&reserved_length), Err(MalformedHvcc));
        let mut arrays = hvcc(1, 2, 2);
        arrays[22] = 1;
        assert_eq!(hvcc_format(&arrays), Err(MalformedHvcc));
        arrays.extend_from_slice(&[33, 0, 1, 0, 4, 0x42]);
        assert_eq!(hvcc_format(&arrays), Err(MalformedHvcc));
        let mut too_long = vec![0u8; MAX_HVCC_LEN + 1];
        too_long[0] = 1;
        assert_eq!(hvcc_format(&too_long), Err(MalformedHvcc));
    }

    #[test]
    fn given_valid_arrays_or_a_truncation_at_every_length_when_read_then_no_panic() {
        let mut full = hvcc(1, 0, 0);
        full[22] = 1;
        full.extend_from_slice(&[33, 0, 1, 0, 4, 0x42, 0x01, 0x01, 0x60]);
        assert!(hvcc_format(&full).is_ok());
        assert!(hvcc_prefix_format(&full[..HVCC_HEADER_LEN], full.len()).is_ok());
        for cut in 0..full.len() {
            let _ = hvcc_format(&full[..cut]);
            let _ = hvcc_prefix_format(&full[..cut.min(HVCC_HEADER_LEN)], full.len());
        }
        assert_eq!(hvcc_prefix_format(&full[..22], full.len()), Err(MalformedHvcc));
        assert_eq!(hvcc_prefix_format(&full[..HVCC_HEADER_LEN], 22), Err(MalformedHvcc));
    }

    #[test]
    fn the_reorder_depth_is_read_from_the_last_temporal_layer() {
        // SPS Main 1280 x 720 à une couche, `sps_max_num_reorder_pics` à 2.
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x5D,
            0xA0, 0x02, 0x80, 0x80, 0x2D, 0x16, 0x59, 0x59, 0xA4, 0x93, 0x2B, 0xC0, 0x40, 0x40, 0x00,
        ];
        assert_eq!((reorder_depth(&sps), sps_id(&sps)), (Ok(2), Ok(0)));
        for cut in 0..sps.len() {
            let _ = reorder_depth(&sps[..cut]);
        }
        assert_eq!(reorder_depth(&sps[..12]), Err(MalformedSps));
        assert_eq!(reorder_depth(&[0x44, 0x01, 0xC1]), Err(MalformedSps), "un PPS");
    }
}
