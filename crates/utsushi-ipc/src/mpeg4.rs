//! Lecture bornee de l'en-tete VOL (Video Object Layer) et de l'en-tete VOP MPEG-4 Part 2
//! (ISO/IEC 14496-2 sections 6.2.2, 6.2.3 et 6.2.5, lot F.6b).
//!
//! Partage entre `utsushi-analyze` (F.6b.2 : pre-validation sonde/demux et verification d'image cle
//! `idx1`) et `utsushi-media` (F.6b.3 : revalidation avant envoi a `Mpeg4s Decoder MFT` et controle
//! des VOL repetes en cours de flux), sans dependance GPU ni Media Foundation.
//! Zero `unsafe`, zero panique : toutes les lectures bit a bit et recherches de start codes sont bornees,
//! et chaque unite est bornee au prochain code de debut `00 00 01`.

use crate::limits::MAX_DIMENSION;

/// Borne maximale de recherche d'un start code VOL ou VOP dans un tampon (64 Kio, egal a `MAX_CODEC_PRIVATE_LEN`).
pub const MAX_VOL_SCAN_BYTES: usize = 64 * 1024;

/// Start code d'un Visual Object (`00 00 01 B5`, porte `visual_object_verid`).
const VISUAL_OBJECT_START_CODE: u8 = 0xB5;

/// Start code d'un VOP (`00 00 01 B6`).
const VOP_START_CODE: u8 = 0xB6;

/// Plafond de bits `1` dans `modulo_time_base` d'un VOP (ISO/IEC 14496-2 6.2.5).
const MAX_MODULO_TIME_BASE_ONES: usize = 64;

/// Type d'image VOP MPEG-4 Part 2 (ISO/IEC 14496-2 tableau 6-20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VopType {
    /// Image intra (`00`, image cle si `coded == true`).
    I,
    /// Image predite (`01`).
    P,
    /// Image bidirectionnelle (`10`).
    B,
    /// Image sprite / GMC (`11`).
    S,
}

/// En-tete VOP extrait (`vop_coding_type` et `vop_coded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VopHeader {
    pub coding_type: VopType,
    /// `true` si `vop_coded == 1`, `false` pour un N-VOP (non code).
    pub coded: bool,
}

impl VopHeader {
    /// Une vraie image cle exige un VOP de type I ET code (`vop_coded == 1`, jamais un N-VOP).
    pub fn is_keyframe(self) -> bool {
        self.coding_type == VopType::I && self.coded
    }
}

/// Caracteristiques extraites d'un en-tete VOL MPEG-4 Part 2.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Dernier `visual_object_verid` (`00 00 01 B5`) herite a la fin de `codec_private` (`1` par defaut).
    pub visual_object_verid: u8,
    pub vop_time_increment_resolution: u16,
    /// Octets bruts du corps du VOL jusqu'au dernier octet lu (masque aux bits consommes) :
    /// garantit que toute difference influant sur le decodage (cadence fixe, matrices, PAR, VBV,
    /// QPel, GMC, dimensions) est detectee par [`Self::same_stream_params`].
    vol_bytes: Vec<u8>,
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
    /// Fin d'unite atteinte avant la fin des champs obligatoires du VOL.
    Truncated,
    /// Champ contradictoire ou interdit (ex. marker bit nul, `vop_time_increment_resolution == 0`,
    /// `fixed_vop_time_increment` hors plage).
    Malformed,
    /// Deux VOL dans le meme bloc ou un VOL repete en cours de flux different.
    Changed,
    /// VOL refuse des sa lecture (ex. forme non rectangulaire).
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

    /// Compare les octets exacts consommes des deux VOL (y compris cadence fixe, matrices, VBV, PAR,
    /// verid et dernier `visual_object_verid` herite).
    pub fn same_stream_params(&self, other: &VolInfo) -> bool {
        self.verid == other.verid
            && self.visual_object_verid == other.visual_object_verid
            && self.vol_bytes == other.vol_bytes
    }

    /// Nombre de bits de `vop_time_increment` deduit de `vop_time_increment_resolution` (ISO/IEC 14496-2 6.2.3).
    pub fn vop_time_increment_bits(&self) -> usize {
        time_increment_bits(self.vop_time_increment_resolution)
    }
}

fn time_increment_bits(res: u16) -> usize {
    if res <= 1 { 1 } else { (16 - (res - 1).leading_zeros()) as usize }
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

    /// Extrait une copie exacte des bits consommes (dernier octet masque aux bits lus).
    fn consumed_bytes(&self) -> Vec<u8> {
        let full_bytes = self.bit_pos / 8;
        let rem_bits = self.bit_pos % 8;
        let mut out = self.data[..full_bytes].to_vec();
        if rem_bits > 0 {
            let mask = !((1u8 << (8 - rem_bits)) - 1);
            out.push(self.data[full_bytes] & mask);
        }
        out
    }
}

fn is_vol_start_code(code: u8) -> bool {
    (0x20..=0x2F).contains(&code)
}

/// Recherche le premier start code `00 00 01 <code>` correspondant au predicat dans `data[start..limit]`.
/// Retourne l'indice de l'octet immediatement apres les 4 octets du start code.
fn find_start_code_in(data: &[u8], start: usize, limit: usize, pred: impl Fn(u8) -> bool) -> Option<usize> {
    let end = data.len().min(limit);
    if end < 4 || start + 4 > end {
        return None;
    }
    let mut i = start;
    while i + 4 <= end {
        if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 && pred(data[i + 3]) {
            return Some(i + 4);
        }
        i += 1;
    }
    None
}

fn find_start_code_from(data: &[u8], start: usize, pred: impl Fn(u8) -> bool) -> Option<usize> {
    find_start_code_in(data, start, MAX_VOL_SCAN_BYTES, pred)
}

/// Retourne la tranche d'une unite a partir de `body_start` jusqu'au prochain start code `00 00 01`
/// (ou `limit`), afin qu'aucune lecture ne deborde dans l'unite suivante.
fn unit_slice_bounded(data: &[u8], body_start: usize) -> &[u8] {
    let limit = data.len().min(MAX_VOL_SCAN_BYTES);
    let end = find_start_code_in(data, body_start.saturating_sub(1), limit, |_| true)
        .map(|next_body| (next_body - 4).max(body_start))
        .unwrap_or(limit);
    &data[body_start..end]
}

/// Lit `visual_object_verid` depuis le corps d'un Visual Object (`00 00 01 B5`).
/// Selon ISO/IEC 14496-2 6.2.2, un `B5` sans `is_visual_object_identifier` (`0`) remet la version heritee a `1`.
fn parse_visual_object_verid(body: &[u8]) -> u8 {
    let mut br = BitReader::new(body);
    if let Ok(true) = br.read_bool()
        && let Ok(v) = br.read_bits(4)
        && v != 0
    {
        return v as u8;
    }
    1
}

enum ScannedUnit<'a> {
    VisualObject(u8),
    Vol(&'a [u8], u8),
}

/// Parcourt en une seule passe lineaire O(N) tous les start codes `00 00 01 <code>` dans `data[..limit]`,
/// en partant de `initial_verid`, en mettant a jour `current_verid` au fil des `B5` et en bornant
/// chaque unite au start code suivant.
/// La recherche suivante repart a `body_start - 1` pour detecter les codes qui se chevauchent
/// (ex. `00 00 01 00 00 01 20`), avec `unit_end = (next_sc - 4).max(body_start)` pour eviter toute panique.
fn scan_units_linear(
    data: &[u8],
    limit: usize,
    initial_verid: u8,
    mut on_unit: impl FnMut(ScannedUnit<'_>) -> Result<(), VolError>,
) -> Result<(), VolError> {
    let bound = data.len().min(limit);
    let mut current_verid = initial_verid;
    let mut sc_pos = find_start_code_in(data, 0, bound, |_| true);
    while let Some(body_start) = sc_pos {
        let code = data[body_start - 1];
        let next_sc = find_start_code_in(data, body_start - 1, bound, |_| true);
        let unit_end = next_sc.map(|p| (p - 4).max(body_start)).unwrap_or(bound);
        let body = &data[body_start..unit_end];
        if code == VISUAL_OBJECT_START_CODE {
            current_verid = parse_visual_object_verid(body);
            on_unit(ScannedUnit::VisualObject(current_verid))?;
        } else if is_vol_start_code(code) {
            on_unit(ScannedUnit::Vol(body, current_verid))?;
        }
        sc_pos = next_sc;
    }
    Ok(())
}

/// Recherche le premier en-tete VOL (`00 00 01 20..=2F`) dans la borne `MAX_VOL_SCAN_BYTES`
/// (meme precede de VOS `B0`, Visual Object `B5`, VO `00..=1F` ou UserData `B2`) et l'analyse.
/// Si le bloc contient plusieurs VOL, tous doivent etre identiques (sinon `Err(VolError::Changed)`).
/// Regle unique partout (ouverture comme lecture) : apres le premier VOL, tout `B5` dont le `verid`
/// differe du dernier `verid` herite (`vol.visual_object_verid`) est refuse (`Err(VolError::Changed)`),
/// que le VOL possede ou non son propre identifiant explicite.
pub fn find_and_parse_vol(data: &[u8]) -> Result<VolInfo, VolError> {
    let mut first: Option<VolInfo> = None;
    scan_units_linear(data, MAX_VOL_SCAN_BYTES, 1, |unit| match unit {
        ScannedUnit::VisualObject(b5_verid) => {
            if let Some(ref vol) = first
                && b5_verid != vol.visual_object_verid
            {
                return Err(VolError::Changed);
            }
            Ok(())
        }
        ScannedUnit::Vol(body, inherited_verid) => {
            let vol = parse_vol_body(body, inherited_verid)?;
            if let Some(ref expected) = first {
                if !expected.same_stream_params(&vol) {
                    return Err(VolError::Changed);
                }
            } else {
                first = Some(vol);
            }
            Ok(())
        }
    })?;
    first.ok_or(VolError::NotFound)
}

/// Verifie tous les en-tetes `B5` et VOL eventuellement repetes dans **tout** le paquet `00dc`
/// (parcours lineaire O(N) sur l'integralite du paquet, deja borne par `MAX_VIDEO_PACKET_LEN` = 16 Mio) :
/// - tout `B5` dont le `verid` differe de `expected.visual_object_verid` -> `Err(VolError::Changed)` ;
/// - un `B5` repete avec le meme `verid` -> accepte ;
/// - aucun VOL dans le paquet -> `Ok(())` ;
/// - un ou plusieurs VOL -> chacun doit etre syntaxiquement valide, supporte, et identique a `expected`
///   (sinon `Err(VolError::Changed)` ou erreur de syntaxe/rejet).
pub fn validate_packet_vols(expected: &VolInfo, packet: &[u8]) -> Result<(), VolError> {
    scan_units_linear(packet, packet.len(), expected.visual_object_verid, |unit| match unit {
        ScannedUnit::VisualObject(b5_verid) => {
            if b5_verid != expected.visual_object_verid {
                return Err(VolError::Changed);
            }
            Ok(())
        }
        ScannedUnit::Vol(body, inherited_verid) => {
            let vol = parse_vol_body(body, inherited_verid)?;
            if !expected.same_stream_params(&vol) {
                return Err(VolError::Changed);
            }
            vol.validate_supported().map_err(VolError::Rejected)?;
            Ok(())
        }
    })
}

/// Lit l'en-tete du premier VOP (`00 00 01 B6`) dans `data` : type (`I`/`P`/`B`/`S`) et `vop_coded`.
/// Requiert le `VolInfo` de reference pour connaitre la largeur en bits de `vop_time_increment`.
/// Un N-VOP (`vop_coded == 0`) renvoie `VopHeader { coding_type, coded: false }` (`is_keyframe() == false`).
pub fn parse_vop_header(vol: &VolInfo, data: &[u8]) -> Option<VopHeader> {
    let body_start = find_start_code_from(data, 0, |c| c == VOP_START_CODE)?;
    let body = unit_slice_bounded(data, body_start);
    let mut br = BitReader::new(body);

    let coding_type = match br.read_bits(2).ok()? {
        0 => VopType::I,
        1 => VopType::P,
        2 => VopType::B,
        3 => VopType::S,
        _ => return None,
    };

    // modulo_time_base : suite bornee de bits `1` suivie d'un `0`.
    let mut ones = 0usize;
    while br.read_bool().ok()? {
        ones += 1;
        if ones > MAX_MODULO_TIME_BASE_ONES {
            return None;
        }
    }
    // marker_bit
    if !br.read_bool().ok()? {
        return None;
    }
    // vop_time_increment
    let inc_bits = vol.vop_time_increment_bits();
    let time_inc = br.read_bits(inc_bits).ok()?;
    if time_inc >= u32::from(vol.vop_time_increment_resolution) {
        return None;
    }
    // marker_bit
    if !br.read_bool().ok()? {
        return None;
    }
    // vop_coded (0 = N-VOP, 1 = image codee).
    let coded = br.read_bool().ok()?;
    Some(VopHeader { coding_type, coded })
}

/// Analyse le corps d'un VOL immediatement apres `00 00 01 2x` (ISO/IEC 14496-2 6.2.3),
/// borne au prochain start code, jusqu'a la fin complete de la structure VOL.
fn parse_vol_body(body: &[u8], inherited_verid: u8) -> Result<VolInfo, VolError> {
    let mut br = BitReader::new(body);

    let _random_accessible_vol = br.read_bool()?;
    let _video_object_type_indication = br.read_bits(8)?;

    let verid = if br.read_bool()? {
        let v = br.read_bits(4)? as u8;
        let _priority = br.read_bits(3)?;
        if v == 0 {
            return Err(VolError::Malformed);
        }
        v
    } else {
        inherited_verid
    };

    let aspect_ratio_info = br.read_bits(4)?;
    if aspect_ratio_info == 0x0F {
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
            // vbv_parameters : 79 bits (5 marker bits).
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
    // Refus immediat de toute forme non rectangulaire (evite d'appliquer la branche texture a binary_only).
    if shape != 0 {
        return Err(VolError::Rejected(VolReject::UnsupportedShape));
    }

    br.expect_marker()?;
    let vop_time_increment_resolution = br.read_bits(16)? as u16;
    if vop_time_increment_resolution == 0 {
        return Err(VolError::Malformed);
    }
    br.expect_marker()?;

    let time_inc_bits = time_increment_bits(vop_time_increment_resolution);
    if br.read_bool()? {
        // fixed_vop_time_increment : 1..vop_time_increment_resolution (ISO/IEC 14496-2 6.2.3),
        // plus le seul cas 1/1 emis par Xvid pour une video a 1 image/s.
        let fixed_inc = br.read_bits(time_inc_bits)?;
        let is_xvid_1fps = vop_time_increment_resolution == 1 && fixed_inc == 1;
        if !is_xvid_1fps && (fixed_inc == 0 || fixed_inc >= u32::from(vop_time_increment_resolution)) {
            return Err(VolError::Malformed);
        }
    }

    br.expect_marker()?;
    let width = br.read_bits(13)?;
    br.expect_marker()?;
    let height = br.read_bits(13)?;
    br.expect_marker()?;

    let interlaced = br.read_bool()?;
    let _obmc_disable = br.read_bool()?;

    let sprite_enable = if verid == 1 { br.read_bits(1)? as u8 } else { br.read_bits(2)? as u8 };
    let gmc = sprite_enable == 2;
    if sprite_enable == 1 || sprite_enable == 2 {
        if sprite_enable == 1 {
            // Static sprite : width(13)+m+height(13)+m+left(13)+m+top(13)+m.
            for _ in 0..4 {
                br.skip_bits(13)?;
                br.expect_marker()?;
            }
        }
        // no_of_sprite_warping_points (6) + sprite_warping_accuracy (2) + sprite_brightness_change (1).
        br.skip_bits(9)?;
        if sprite_enable == 1 {
            // low_latency_sprite_enable (1).
            br.skip_bits(1)?;
        }
    }

    let mut bits_per_pixel = 8u8;
    if br.read_bool()? {
        // not_8_bit
        let _quant_precision = br.read_bits(4)?;
        bits_per_pixel = br.read_bits(4)? as u8;
    }

    // quant_type (1) : matrices de quantification intra / non-intra optionnelles.
    if br.read_bool()? {
        if br.read_bool()? {
            skip_quant_matrix(&mut br)?;
        }
        if br.read_bool()? {
            skip_quant_matrix(&mut br)?;
        }
    }

    let quarter_sample = if verid != 1 { br.read_bool()? } else { false };

    // Fin obligatoire du VOL (ISO/IEC 14496-2 6.2.3) : ne pas accepter un VOL tronque apres quarter_sample.
    let complexity_estimation_disable = br.read_bool()?;
    if !complexity_estimation_disable {
        skip_complexity_estimation_header(&mut br)?;
    }
    let _resync_marker_disable = br.read_bool()?;
    let data_partitioned = br.read_bool()?;
    if data_partitioned {
        let _reversible_vlc = br.read_bool()?;
    }
    if verid != 1 {
        let newpred_enable = br.read_bool()?;
        if newpred_enable {
            br.skip_bits(3)?; // requested_upstream_message_type (2) + newpred_segment_type (1)
        }
        let _reduced_resolution_vop_enable = br.read_bool()?;
    }
    let scalability = br.read_bool()?;
    if scalability {
        // hierarchy_type(1) + ref_layer_id(4) + ref_layer_sampling_direc(1)
        // + hor_n(5) + hor_m(5) + vert_n(5) + vert_m(5) + enhancement_type(1) = 27 bits.
        br.skip_bits(27)?;
    }

    let vol_bytes = br.consumed_bytes();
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
        visual_object_verid: inherited_verid,
        vop_time_increment_resolution,
        vol_bytes,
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

/// Lit/saute `define_vop_complexity_estimation_header` (ISO/IEC 14496-2 6.2.3.1).
/// En methode 1, `version2_complexity_estimation_disable` depend uniquement de `estimation_method == 1`,
/// pas de `verid`.
fn skip_complexity_estimation_header(br: &mut BitReader<'_>) -> Result<(), VolError> {
    let estimation_method = br.read_bits(2)?;
    if estimation_method == 0 || estimation_method == 1 {
        // shape_complexity_estimation_disable
        if !br.read_bool()? {
            br.skip_bits(6)?;
        }
        // texture_complexity_estimation_set_1_disable
        if !br.read_bool()? {
            br.skip_bits(4)?;
        }
        br.expect_marker()?;
        // texture_complexity_estimation_set_2_disable
        if !br.read_bool()? {
            br.skip_bits(4)?;
        }
        // motion_compensation_complexity_disable
        if !br.read_bool()? {
            br.skip_bits(6)?;
        }
        br.expect_marker()?;
        if estimation_method == 1 && !br.read_bool()? {
            // version2_complexity_estimation_disable == 0 : sadct (1) + quarterpel (1).
            br.skip_bits(2)?;
        }
    }
    Ok(())
}
