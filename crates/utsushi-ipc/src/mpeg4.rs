//! Lecture bornee de l'en-tete VOL (Video Object Layer) et du type de VOP MPEG-4 Part 2
//! (ISO/IEC 14496-2 sections 6.2.3 et 6.2.5, lot F.6b).
//!
//! Partage entre `utsushi-analyze` (F.6b.2 : pre-validation sonde/demux et verification d'image cle
//! `idx1`) et `utsushi-media` (F.6b.3 : revalidation avant envoi a `Mpeg4s Decoder MFT` et controle
//! des VOL repetes en cours de flux), sans dependance GPU ni Media Foundation.
//! Zero `unsafe`, zero panique : toutes les lectures bit a bit et recherches de start codes sont bornees.

use crate::limits::MAX_DIMENSION;

/// Borne maximale de recherche d'un start code VOL ou VOP dans un tampon (64 Kio, egal a `MAX_CODEC_PRIVATE_LEN`).
pub const MAX_VOL_SCAN_BYTES: usize = 64 * 1024;

/// Start code d'un VOP (`00 00 01 B6`).
const VOP_START_CODE: u8 = 0xB6;

/// Type d'image VOP MPEG-4 Part 2 (ISO/IEC 14496-2 tableau 6-20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VopType {
    /// Image intra (`00`, image cle).
    I,
    /// Image predite (`01`).
    P,
    /// Image bidirectionnelle (`10`).
    B,
    /// Image sprite / GMC (`11`).
    S,
}

/// Caracteristiques extraites d'un en-tete VOL MPEG-4 Part 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolInfo {
    pub width: u32,
    pub height: u32,
    /// `1` = 4:2:0 (valeur par defaut ISO/IEC 14496-2 quand `vol_control_parameters == 0`).
    pub chroma_format_idc: u8,
    /// `8` par defaut quand `not_8_bit == 0`.
    pub bits_per_pixel: u8,
    /// `0` = rectangular (`video_object_layer_shape`).
    pub shape: u8,
    pub interlaced: bool,
    /// QPel (`quarter_sample`, present si `verid != 1`).
    pub quarter_sample: bool,
    /// GMC (`sprite_enable == 2`).
    pub gmc: bool,
    /// Valeur brute de `sprite_enable` (`0` = aucun, `1` = static sprite, `2` = GMC, `3` = reserve).
    pub sprite_enable: u8,
    pub verid: u8,
    pub vop_time_increment_resolution: u16,
}

/// Motif de refus d'un VOL syntaxiquement valide mais hors perimetre pris en charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolReject {
    /// Dimensions nulles ou impaires (incompatibles avec NV12).
    InvalidDimensions,
    /// Dimensions superieures a `MAX_DIMENSION`.
    DimensionsTooLarge,
    /// Forme non rectangulaire (`video_object_layer_shape != 0`).
    UnsupportedShape,
    /// Chrominance autre que 4:2:0 (`chroma_format_idc != 1`).
    UnsupportedChroma,
    /// Precision autre que 8 bits (`bits_per_pixel != 8`).
    UnsupportedBitDepth,
    /// Entrelace (`interlaced == 1`, refuse par defaut : MFT configuree en progressif uniquement).
    UnsupportedInterlaced,
    /// Quarter-pixel motion compensation (`quarter_sample == 1`).
    UnsupportedQpel,
    /// Global Motion Compensation ou sprite (`sprite_enable != 0`).
    UnsupportedGmc,
}

/// Erreur de recherche, de syntaxe ou de coherence d'un en-tete VOL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolError {
    /// Aucun start code VOL (`00 00 01 20..=2F`) dans la borne `MAX_VOL_SCAN_BYTES`.
    NotFound,
    /// Fin de tampon atteinte avant la fin des champs obligatoires du VOL.
    Truncated,
    /// Champ contradictoire ou interdit (ex. marker bit nul, `vop_time_increment_resolution == 0`).
    Malformed,
    /// Un VOL repete en cours de flux differe du VOL de `StreamInit`.
    Changed,
    /// VOL syntaxiquement valide mais caracteristique refusee.
    Rejected(VolReject),
}

impl VolInfo {
    /// Verifie que toutes les caracteristiques du VOL entrent dans le perimetre pris en charge par F.6b.
    pub fn validate_supported(&self) -> Result<(), VolReject> {
        if self.shape != 0 {
            return Err(VolReject::UnsupportedShape);
        }
        if self.width > MAX_DIMENSION || self.height > MAX_DIMENSION {
            return Err(VolReject::DimensionsTooLarge);
        }
        if self.width == 0 || self.height == 0 || !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(VolReject::InvalidDimensions);
        }
        if self.chroma_format_idc != 1 {
            return Err(VolReject::UnsupportedChroma);
        }
        if self.bits_per_pixel != 8 {
            return Err(VolReject::UnsupportedBitDepth);
        }
        if self.interlaced {
            return Err(VolReject::UnsupportedInterlaced);
        }
        if self.quarter_sample {
            return Err(VolReject::UnsupportedQpel);
        }
        if self.gmc || self.sprite_enable != 0 {
            return Err(VolReject::UnsupportedGmc);
        }
        Ok(())
    }

    /// Indique si deux VOL declarent exactement les memes parametres de flux.
    pub fn same_stream_params(&self, other: &VolInfo) -> bool {
        self == other
    }
}

/// Lecteur bit a bit borne, sans panique ni `unsafe`.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: usize) -> Result<u32, VolError> {
        debug_assert!(count <= 32);
        let total_bits = self.data.len().saturating_mul(8);
        let end = self.bit_pos.checked_add(count).ok_or(VolError::Truncated)?;
        if end > total_bits {
            return Err(VolError::Truncated);
        }
        let mut val = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit_pos / 8];
            let shift = 7 - (self.bit_pos % 8);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Ok(val)
    }

    fn read_bool(&mut self) -> Result<bool, VolError> {
        Ok(self.read_bits(1)? != 0)
    }

    fn expect_marker(&mut self) -> Result<(), VolError> {
        if !self.read_bool()? {
            return Err(VolError::Malformed);
        }
        Ok(())
    }

    fn skip_bits(&mut self, count: usize) -> Result<(), VolError> {
        let total_bits = self.data.len().saturating_mul(8);
        let end = self.bit_pos.checked_add(count).ok_or(VolError::Truncated)?;
        if end > total_bits {
            return Err(VolError::Truncated);
        }
        self.bit_pos = end;
        Ok(())
    }
}

fn is_vol_start_code(code: u8) -> bool {
    (0x20..=0x2F).contains(&code)
}

/// Recherche le premier start code `00 00 01 <code>` correspondant au predicat dans `data[start..limit]`.
/// Retourne l'indice de l'octet immediatement apres les 4 octets du start code.
fn find_start_code_from(data: &[u8], start: usize, pred: impl Fn(u8) -> bool) -> Option<usize> {
    let limit = data.len().min(MAX_VOL_SCAN_BYTES);
    if limit < 4 || start + 4 > limit {
        return None;
    }
    let mut i = start;
    while i + 4 <= limit {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 && pred(data[i + 3]) {
            return Some(i + 4);
        }
        i += 1;
    }
    None
}

/// Recherche le premier en-tete VOL (`00 00 01 20..=2F`) dans la borne `MAX_VOL_SCAN_BYTES`
/// (meme precede de VOS `B0`, VO `00..=1F` ou UserData `B2`) et l'analyse.
pub fn find_and_parse_vol(data: &[u8]) -> Result<VolInfo, VolError> {
    let body_start = find_start_code_from(data, 0, is_vol_start_code).ok_or(VolError::NotFound)?;
    let limit = data.len().min(MAX_VOL_SCAN_BYTES);
    parse_vol_body(&data[body_start..limit])
}

/// Verifie tous les en-tetes VOL eventuellement repetes dans un paquet `00dc` :
/// - aucun VOL dans le paquet -> `Ok(())` ;
/// - un ou plusieurs VOL -> chacun doit etre syntaxiquement valide, supporte, et identique a `expected`
///   (sinon `Err(VolError::Changed)` ou erreur de syntaxe).
pub fn validate_packet_vols(expected: &VolInfo, packet: &[u8]) -> Result<(), VolError> {
    let limit = packet.len().min(MAX_VOL_SCAN_BYTES);
    let mut cursor = 0usize;
    while let Some(body_start) = find_start_code_from(packet, cursor, is_vol_start_code) {
        let vol = parse_vol_body(&packet[body_start..limit])?;
        if !expected.same_stream_params(&vol) {
            return Err(VolError::Changed);
        }
        vol.validate_supported().map_err(VolError::Rejected)?;
        cursor = body_start;
    }
    Ok(())
}

/// Lit le type de codage (`I`, `P`, `B`, `S`) du premier VOP (`00 00 01 B6`) dans `data` (borne `MAX_VOL_SCAN_BYTES`).
pub fn parse_vop_coding_type(data: &[u8]) -> Option<VopType> {
    let body_start = find_start_code_from(data, 0, |c| c == VOP_START_CODE)?;
    let first_byte = *data.get(body_start)?;
    match first_byte >> 6 {
        0 => Some(VopType::I),
        1 => Some(VopType::P),
        2 => Some(VopType::B),
        3 => Some(VopType::S),
        _ => None,
    }
}

/// Analyse le corps d'un VOL immediatement apres les 4 octets `00 00 01 2x` (ISO/IEC 14496-2 6.2.3).
fn parse_vol_body(body: &[u8]) -> Result<VolInfo, VolError> {
    let mut br = BitReader::new(body);

    let _random_accessible_vol = br.read_bool()?;
    let _video_object_type_indication = br.read_bits(8)?;

    let verid = if br.read_bool()? {
        let v = br.read_bits(4)? as u8;
        let _priority = br.read_bits(3)?;
        v
    } else {
        1
    };

    let aspect_ratio_info = br.read_bits(4)?;
    if aspect_ratio_info == 0x0F {
        // Extended PAR : par_width (8) + par_height (8).
        let par_w = br.read_bits(8)?;
        let par_h = br.read_bits(8)?;
        if par_w == 0 || par_h == 0 {
            return Err(VolError::Malformed);
        }
    }

    let mut chroma_format_idc = 1u8; // 4:2:0 par defaut.
    if br.read_bool()? {
        chroma_format_idc = br.read_bits(2)? as u8;
        let _low_delay = br.read_bool()?;
        if br.read_bool()? {
            // vbv_parameters : 79 bits (avec 5 marker bits).
            let _first_half_bit_rate = br.read_bits(15)?;
            br.expect_marker()?;
            let _latter_half_bit_rate = br.read_bits(15)?;
            br.expect_marker()?;
            let _first_half_vbv_buffer_size = br.read_bits(15)?;
            br.expect_marker()?;
            let _latter_half_vbv_buffer_size = br.read_bits(3)?;
            let _first_half_vbv_occupancy = br.read_bits(11)?;
            br.expect_marker()?;
            let _latter_half_vbv_occupancy = br.read_bits(15)?;
            br.expect_marker()?;
        }
    }

    let shape = br.read_bits(2)? as u8;
    if shape == 3 && verid != 1 {
        // Grayscale shape extension (4 bits).
        br.skip_bits(4)?;
    }

    br.expect_marker()?;
    let vop_time_increment_resolution = br.read_bits(16)? as u16;
    if vop_time_increment_resolution == 0 {
        return Err(VolError::Malformed);
    }
    br.expect_marker()?;

    let time_inc_bits = if vop_time_increment_resolution <= 1 {
        1usize
    } else {
        (16 - (vop_time_increment_resolution - 1).leading_zeros()) as usize
    };
    if br.read_bool()? {
        br.skip_bits(time_inc_bits)?;
    }

    let (width, height) = if shape == 0 {
        br.expect_marker()?;
        let w = br.read_bits(13)?;
        br.expect_marker()?;
        let h = br.read_bits(13)?;
        br.expect_marker()?;
        (w, h)
    } else {
        // Forme non rectangulaire : sera refusee par `validate_supported()`.
        (0, 0)
    };

    let interlaced = br.read_bool()?;
    let _obmc_disable = br.read_bool()?;

    let sprite_enable = if verid == 1 { br.read_bits(1)? as u8 } else { br.read_bits(2)? as u8 };
    let gmc = sprite_enable == 2;
    if sprite_enable == 1 || sprite_enable == 2 {
        if sprite_enable == 1 {
            // Static sprite : width(13)+m+height(13)+m+left(13)+m+top(13)+m = 56 bits.
            br.skip_bits(13)?;
            br.expect_marker()?;
            br.skip_bits(13)?;
            br.expect_marker()?;
            br.skip_bits(13)?;
            br.expect_marker()?;
            br.skip_bits(13)?;
            br.expect_marker()?;
        }
        // no_of_sprite_warping_points (6) + sprite_warping_accuracy (2) + sprite_brightness_change (1)
        br.skip_bits(9)?;
        if sprite_enable == 1 {
            // low_latency_sprite_enable (1)
            br.skip_bits(1)?;
        }
    }

    if verid != 1 && shape != 0 {
        // sadct_disable (1)
        br.skip_bits(1)?;
    }

    let mut bits_per_pixel = 8u8;
    if br.read_bool()? {
        // not_8_bit
        let _quant_precision = br.read_bits(4)?;
        bits_per_pixel = br.read_bits(4)? as u8;
    }

    if shape == 3 {
        // Grayscale : no_gray_quant_update(1) + composition_method(1) + linear_composition(1)
        br.skip_bits(3)?;
    }

    // quant_type (1) : si 1, matrices de quantification intra/inter optionnelles (jusqu'a 64 octets chacune).
    if br.read_bool()? {
        // load_intra_quant_mat
        if br.read_bool()? {
            skip_quant_matrix(&mut br)?;
        }
        // load_nonintra_quant_mat
        if br.read_bool()? {
            skip_quant_matrix(&mut br)?;
        }
    }

    let quarter_sample = if verid != 1 { br.read_bool()? } else { false };

    Ok(VolInfo {
        width,
        height,
        chroma_format_idc,
        bits_per_pixel,
        shape,
        interlaced,
        quarter_sample,
        gmc,
        sprite_enable,
        verid,
        vop_time_increment_resolution,
    })
}

fn skip_quant_matrix(br: &mut BitReader<'_>) -> Result<(), VolError> {
    for _ in 0..64 {
        let v = br.read_bits(8)?;
        if v == 0 {
            break;
        }
    }
    Ok(())
}
