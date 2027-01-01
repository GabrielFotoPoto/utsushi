//! Conversion `avcC` (H.264) et `hvcC` (HEVC) vers flux élémentaire Annex B (sous-lot F.2a).
//! Zéro `unsafe`, zéro panique : chaque taille (bloc `CodecPrivate`, préfixe NALU de 1, 2 ou 4 octets,
//! taille de sortie Annex B) est vérifiée contre les bornes avant toute allocation.

use utsushi_ipc::mpeg4::{VolError, VolInfo, VolReject, find_and_parse_vol, validate_packet_vols};
use utsushi_ipc::packet::{MAX_CODEC_PRIVATE_LEN, MAX_VIDEO_PACKET_LEN};
use utsushi_ipc::{Codec, ErrorCode, PixelFormat};

use crate::error::Fail;

/// Code de départ Annex B sur 4 octets.
const START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// Types NALU HEVC (ITU-T H.265, tableau 7-1) utilisés pour le filtrage open-GOP au seek (F.2d.2).
pub const HEVC_NAL_TRAIL_N: u8 = 0;
pub const HEVC_NAL_TRAIL_R: u8 = 1;
pub const HEVC_NAL_RADL_N: u8 = 6;
pub const HEVC_NAL_RADL_R: u8 = 7;
pub const HEVC_NAL_RASL_N: u8 = 8;
pub const HEVC_NAL_RASL_R: u8 = 9;
pub const HEVC_NAL_BLA_W_LP: u8 = 16;
pub const HEVC_NAL_BLA_N_LP: u8 = 18;
pub const HEVC_NAL_IDR_W_RADL: u8 = 19;
pub const HEVC_NAL_IDR_N_LP: u8 = 20;
pub const HEVC_NAL_CRA_NUT: u8 = 21;
const HEVC_NAL_VCL_MAX: u8 = 31;

/// Extrait le type d'unité NALU HEVC (`(nal[0] >> 1) & 0x3F`, H.265 7.3.1.2).
/// Retourne `None` si l'unité NALU a moins de 2 octets d'en-tête.
pub fn hevc_nal_unit_type(nal: &[u8]) -> Option<u8> {
    if nal.len() < 2 {
        return None;
    }
    Some((nal[0] >> 1) & 0x3F)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenGopState {
    /// Après ouverture ou `discontinuity` : attend le premier point d'accès aléatoire (IRAP).
    AwaitFirstIrap,
    /// Juste après un `CRA` suivant une discontinuité : filtre les `RASL_N`/`RASL_R` (8/9).
    SkipRaslAfterCra,
    /// Lecture continue : toutes les références sont dans le DPB, aucun filtrage.
    PassThrough,
}

/// Filtre HEVC open-GOP (F.2d.2) : après un seek (`discontinuity`) ou l'ouverture sur un `CRA`
/// (NAL 21), ignore les trames `RASL_N`/`RASL_R` (NAL 8/9) associées dont les références sont
/// absentes, jusqu'à la première image non-leading (trailing ou nouvel IRAP).
#[derive(Debug, Clone)]
pub struct HevcOpenGopFilter {
    state: OpenGopState,
}

impl Default for HevcOpenGopFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl HevcOpenGopFilter {
    pub fn new() -> Self {
        Self { state: OpenGopState::AwaitFirstIrap }
    }

    /// À appeler à l'ouverture (`StreamInit`), au `Seek` ou sur un paquet portant `discontinuity`.
    pub fn on_discontinuity(&mut self) {
        self.state = OpenGopState::AwaitFirstIrap;
    }

    /// Convertit un paquet length-prefixed en Annex B en appliquant le filtrage HEVC open-GOP.
    /// Retourne `Ok(None)` si le paquet ne contenait que des NALU `RASL` à ignorer.
    pub fn filter_packet_to_annexb(
        &mut self,
        config: &CodecConfig,
        packet: &[u8],
        prepend_params: bool,
    ) -> Result<Option<Vec<u8>>, Fail> {
        if config.codec != Codec::Hevc {
            return packet_to_annexb(config, packet, prepend_params).map(Some);
        }
        if packet.len() > MAX_VIDEO_PACKET_LEN {
            return Err(Fail::new(ErrorCode::LimitExceeded, "packet limit"));
        }
        if !matches!(config.nal_length_size, 1 | 2 | 4) {
            return Err(Fail::new(ErrorCode::CorruptMedia, "invalid nal_length_size"));
        }

        // Passe 1 : validation de toutes les longueurs NALU et classification VCL avant toute allocation.
        let n = config.nal_length_size;
        let mut pos = 0usize;
        let mut has_cra = false;
        let mut has_other_irap = false;
        let mut has_rasl = false;
        let mut has_non_leading_vcl = false;
        let mut has_kept_vcl = false;
        let mut non_empty_nals = 0usize;

        while pos < packet.len() {
            let nal_len = read_nal_length(packet, pos, n)?;
            pos = pos.checked_add(n).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal pos overflow"))?;
            let end = pos.checked_add(nal_len).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal end overflow"))?;
            if end > packet.len() {
                return Err(Fail::new(ErrorCode::CorruptMedia, "nal length exceeds packet"));
            }
            if nal_len > 0 {
                non_empty_nals += 1;
                let nal = packet.get(pos..end).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal slice"))?;
                if let Some(t) = hevc_nal_unit_type(nal)
                    && t <= HEVC_NAL_VCL_MAX
                {
                    match t {
                        HEVC_NAL_CRA_NUT => {
                            has_cra = true;
                            has_kept_vcl = true;
                        }
                        HEVC_NAL_BLA_W_LP..=HEVC_NAL_IDR_N_LP => {
                            has_other_irap = true;
                            has_kept_vcl = true;
                        }
                        HEVC_NAL_RASL_N | HEVC_NAL_RASL_R => {
                            has_rasl = true;
                            if self.state == OpenGopState::PassThrough {
                                has_kept_vcl = true;
                            }
                        }
                        HEVC_NAL_RADL_N | HEVC_NAL_RADL_R => {
                            has_kept_vcl = true;
                        }
                        _ => {
                            has_non_leading_vcl = true;
                            has_kept_vcl = true;
                        }
                    }
                }
            }
            pos = end;
        }

        if non_empty_nals == 0 && !prepend_params {
            return Err(Fail::new(ErrorCode::CorruptMedia, "empty annexb packet"));
        }

        let drop_rasl = self.state != OpenGopState::PassThrough;
        // Mise à jour de l'automate open-GOP selon les NALU VCL présents dans ce paquet.
        match self.state {
            OpenGopState::AwaitFirstIrap => {
                if has_cra {
                    self.state = OpenGopState::SkipRaslAfterCra;
                } else if has_other_irap || has_non_leading_vcl {
                    self.state = OpenGopState::PassThrough;
                }
            }
            OpenGopState::SkipRaslAfterCra => {
                if has_non_leading_vcl || has_other_irap || has_cra {
                    self.state = OpenGopState::PassThrough;
                }
            }
            OpenGopState::PassThrough => {}
        }

        // Si le paquet contenait des RASL à filtrer et aucun autre NALU VCL à décoder, on l'ignore entièrement.
        if drop_rasl && has_rasl && !has_kept_vcl {
            return Ok(None);
        }

        if !drop_rasl || !has_rasl {
            return packet_to_annexb(config, packet, prepend_params).map(Some);
        }

        // Cas mixte rare : le paquet contient des RASL à retirer ET d'autres NALU VCL à conserver.
        let mut total_len = if prepend_params { config.parameter_sets_annexb.len() } else { 0 };
        pos = 0;
        while pos < packet.len() {
            let nal_len = read_nal_length(packet, pos, n)?;
            pos += n;
            let end = pos + nal_len;
            if nal_len > 0 {
                let nal = packet.get(pos..end).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal slice"))?;
                let is_rasl = matches!(hevc_nal_unit_type(nal), Some(HEVC_NAL_RASL_N | HEVC_NAL_RASL_R));
                if !is_rasl {
                    total_len = total_len
                        .checked_add(START_CODE.len())
                        .and_then(|v| v.checked_add(nal_len))
                        .ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "annexb size overflow"))?;
                    if total_len > MAX_VIDEO_PACKET_LEN {
                        return Err(Fail::new(ErrorCode::LimitExceeded, "annexb output limit"));
                    }
                }
            }
            pos = end;
        }
        if total_len == 0 {
            return Ok(None);
        }
        let mut out = Vec::with_capacity(total_len);
        if prepend_params {
            out.extend_from_slice(&config.parameter_sets_annexb);
        }
        pos = 0;
        while pos < packet.len() {
            let nal_len = read_nal_length(packet, pos, n)?;
            pos += n;
            let end = pos + nal_len;
            if nal_len > 0 {
                let nal = packet.get(pos..end).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal slice"))?;
                let is_rasl = matches!(hevc_nal_unit_type(nal), Some(HEVC_NAL_RASL_N | HEVC_NAL_RASL_R));
                if !is_rasl {
                    out.extend_from_slice(&START_CODE);
                    out.extend_from_slice(nal);
                }
            }
            pos = end;
        }
        Ok(Some(out))
    }
}

/// Configuration extraite de `avcC` ou `hvcC`, prête à être injectée en Annex B.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecConfig {
    pub codec: Codec,
    /// Format de pixels négocié d'après `avcC` ou `hvcC` (`Nv12` en 8 bits 4:2:0, `P010` en HEVC Main 10 4:2:0).
    pub pixel_format: PixelFormat,
    /// Longueur en octets du préfixe de taille NALU dans les paquets (1, 2 ou 4 ; 0 pour MPEG-4 Part 2).
    pub nal_length_size: usize,
    /// Jeux de paramètres (SPS/PPS pour H.264 ; VPS/SPS/PPS pour HEVC ; VOL brut pour MPEG-4 Part 2).
    pub parameter_sets_annexb: Vec<u8>,
    /// Caracteristiques VOL validees pour `Codec::Mpeg4Part2` (`None` pour H.264/HEVC).
    pub mpeg4_vol: Option<VolInfo>,
}

impl CodecConfig {
    /// Analyse `codec_private` (`avcC` pour H.264, `hvcC` pour HEVC, VOL pour MPEG-4 Part 2) avec bornes strictes (<= 64 Kio).
    pub fn parse(codec: Codec, codec_private: &[u8]) -> Result<CodecConfig, Fail> {
        if codec_private.len() > MAX_CODEC_PRIVATE_LEN {
            return Err(Fail::new(ErrorCode::LimitExceeded, "codec_private limit"));
        }
        match codec {
            Codec::H264 => parse_avcc(codec_private),
            Codec::Hevc => parse_hvcc(codec_private),
            Codec::Mpeg4Part2 => parse_mpeg4_vol(codec_private),
            _ => Err(Fail::new(ErrorCode::UnsupportedFormat, "codec_private unsupported codec")),
        }
    }

    /// Verifie la coherence du VOL MPEG-4 Part 2 avec les dimensions annoncees par `StreamInit`
    /// avant toute ouverture ou reinitialisation (`FLUSH`) de la MFT.
    pub fn validate_stream_dimensions(&self, width: u32, height: u32) -> Result<(), Fail> {
        if let Some(ref vol) = self.mpeg4_vol
            && (vol.width != width || vol.height != height)
        {
            return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol dimensions mismatch"));
        }
        Ok(())
    }
}

/// Analyse un bloc `avcC` (ISO/IEC 14496-15) et produit les SPS/PPS en Annex B.
pub fn parse_avcc(data: &[u8]) -> Result<CodecConfig, Fail> {
    if data.len() > MAX_CODEC_PRIVATE_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "avcC limit"));
    }
    if data.len() < 7 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC too short"));
    }
    if *data.first().ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC empty"))? != 1 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC version"));
    }
    let length_size_minus_one =
        usize::from(*data.get(4).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC truncated"))? & 0x03);
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC nal_length_size"));
    }

    let mut pos = 5usize;
    let num_sps = usize::from(*data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC num_sps"))? & 0x1F);
    pos += 1;

    let mut annexb = Vec::new();
    for _ in 0..num_sps {
        let len = usize::from(read_be_u16(data, &mut pos)?);
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
    }

    let num_pps = usize::from(*data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "avcC num_pps"))?);
    pos += 1;
    for _ in 0..num_pps {
        let len = usize::from(read_be_u16(data, &mut pos)?);
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
    }

    if annexb.is_empty() {
        return Err(Fail::new(ErrorCode::CorruptMedia, "avcC no parameter sets"));
    }
    reject_undecodable_h264(data)?;
    Ok(CodecConfig {
        codec: Codec::H264,
        pixel_format: PixelFormat::Nv12,
        nal_length_size,
        parameter_sets_annexb: annexb,
        mpeg4_vol: None,
    })
}

/// Le décodeur H.264 système ne sort que du NV12 (8 bits, 4:2:0) : tout autre flux est refusé avant la création du
/// décodeur et du pool, d'après chaque SPS (pas d'après le profil seul). Un SPS illisible est un média corrompu.
fn reject_undecodable_h264(avcc: &[u8]) -> Result<(), Fail> {
    let formats = utsushi_ipc::h264::avcc_sps_formats(avcc)
        .map_err(|_| Fail::new(ErrorCode::CorruptMedia, "avcC sps unreadable"))?;
    // Tous les SPS partent au décodeur : chacun est contrôlé, pas seulement le premier. Même priorité que la sonde :
    // la profondeur de bits d'abord (sur tous les SPS), puis la chrominance.
    if formats.iter().any(|format| format.is_high_bit_depth()) {
        return Err(Fail::new(ErrorCode::UnsupportedBitDepth, "avcC bit depth above 8"));
    }
    if formats.iter().any(|format| format.chroma_format_idc != 1) {
        return Err(Fail::new(ErrorCode::UnsupportedChroma, "avcC chroma not 4:2:0"));
    }
    Ok(())
}

/// Analyse un bloc `hvcC` (ISO/IEC 14496-15) et produit les VPS/SPS/PPS en Annex B.
pub fn parse_hvcc(data: &[u8]) -> Result<CodecConfig, Fail> {
    if data.len() > MAX_CODEC_PRIVATE_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "hvcC limit"));
    }
    if data.len() < 23 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC too short"));
    }
    let length_size_minus_one =
        usize::from(*data.get(21).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC truncated"))? & 0x03);
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC nal_length_size"));
    }

    let num_arrays = usize::from(*data.get(22).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC num_arrays"))?);
    let mut pos = 23usize;
    let mut annexb = Vec::new();

    for _ in 0..num_arrays {
        let _header = *data.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "hvcC array header"))?;
        pos += 1;
        let num_nalus = usize::from(read_be_u16(data, &mut pos)?);
        for _ in 0..num_nalus {
            let len = usize::from(read_be_u16(data, &mut pos)?);
            let slice = take_slice(data, &mut pos, len)?;
            push_nal(&mut annexb, slice, MAX_CODEC_PRIVATE_LEN)?;
        }
    }

    if annexb.is_empty() {
        return Err(Fail::new(ErrorCode::CorruptMedia, "hvcC no parameter sets"));
    }
    let pixel_format = classify_hevc_hvcc(data)?;
    Ok(CodecConfig {
        codec: Codec::Hevc,
        pixel_format,
        nal_length_size,
        parameter_sets_annexb: annexb,
        mpeg4_vol: None,
    })
}

/// Le décodeur HEVC matériel sort du NV12 (8 bits, 4:2:0) ou du P010 (Main 10, 4:2:0) : tout autre flux
/// (12 bits, 4:2:2, 4:4:4, profondeur asymétrique) est refusé avant la création du décodeur et du pool.
fn classify_hevc_hvcc(hvcc: &[u8]) -> Result<PixelFormat, Fail> {
    let format =
        utsushi_ipc::hevc::hvcc_format(hvcc).map_err(|_| Fail::new(ErrorCode::CorruptMedia, "hvcC unreadable"))?;
    if format.is_nv12() {
        Ok(PixelFormat::Nv12)
    } else if format.is_main10_420() {
        Ok(PixelFormat::P010)
    } else if format.chroma_format_idc != 1 {
        Err(Fail::new(ErrorCode::UnsupportedChroma, "hvcC chroma not 4:2:0"))
    } else {
        Err(Fail::new(ErrorCode::UnsupportedBitDepth, "hvcC unsupported bit depth"))
    }
}

fn map_vol_reject(reject: VolReject) -> Fail {
    match reject {
        VolReject::DimensionsTooLarge => Fail::new(ErrorCode::LimitExceeded, "mpeg4 vol dimensions > MAX_DIMENSION"),
        VolReject::InvalidDimensions => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol invalid dimensions"),
        VolReject::UnsupportedBitDepth => Fail::new(ErrorCode::UnsupportedBitDepth, "mpeg4 vol bit depth != 8"),
        VolReject::UnsupportedChroma => Fail::new(ErrorCode::UnsupportedChroma, "mpeg4 vol chroma != 4:2:0"),
        VolReject::UnsupportedShape => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol non-rectangular"),
        VolReject::UnsupportedInterlaced => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol interlaced"),
        VolReject::UnsupportedQpel => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol qpel"),
        VolReject::UnsupportedGmc => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol gmc"),
    }
}

fn map_vol_error(err: VolError) -> Fail {
    match err {
        VolError::NotFound => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol missing"),
        VolError::Truncated => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol truncated"),
        VolError::Malformed => Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol malformed"),
        VolError::Changed => Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol changed"),
        VolError::Rejected(r) => map_vol_reject(r),
    }
}

/// Analyse et valide l'en-tete VOL MPEG-4 Part 2 via `utsushi_ipc::mpeg4` (lot F.6b).
/// Les paquets `00dc` sont ensuite controles pour tout VOL repete puis transmis tels quels (N-VOPs conserves).
fn parse_mpeg4_vol(data: &[u8]) -> Result<CodecConfig, Fail> {
    if data.is_empty() {
        return Err(Fail::new(ErrorCode::CorruptMedia, "mpeg4 vol empty"));
    }
    if data.len() > MAX_CODEC_PRIVATE_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "mpeg4 vol limit"));
    }
    let vol = find_and_parse_vol(data).map_err(map_vol_error)?;
    vol.validate_supported().map_err(map_vol_reject)?;
    Ok(CodecConfig {
        codec: Codec::Mpeg4Part2,
        pixel_format: PixelFormat::Nv12,
        nal_length_size: 0,
        parameter_sets_annexb: data.to_vec(),
        mpeg4_vol: Some(vol),
    })
}

/// Convertit un paquet length-prefixed (`avcC`/`hvcC`) en Annex B.
/// Pour `Codec::Mpeg4Part2`, verifie tout en-tete VOL repete dans le paquet (identique accepte,
/// different ou QPel/GMC refuse avant tout envoi a la MFT) puis renvoie les octets bruts (N-VOPs conserves).
/// Valide intégralement les préfixes de longueur NALU et calcule la taille finale avant toute allocation.
/// Si `prepend_params` est vrai (démarrage, image clé ou après seek), préfixe par les SPS/PPS/VPS.
pub fn packet_to_annexb(config: &CodecConfig, packet: &[u8], prepend_params: bool) -> Result<Vec<u8>, Fail> {
    if packet.len() > MAX_VIDEO_PACKET_LEN {
        return Err(Fail::new(ErrorCode::LimitExceeded, "packet limit"));
    }
    if config.codec == Codec::Mpeg4Part2 {
        if packet.is_empty() {
            return Err(Fail::new(ErrorCode::CorruptMedia, "empty mpeg4 packet"));
        }
        let expected_vol =
            config.mpeg4_vol.as_ref().ok_or_else(|| Fail::new(ErrorCode::Internal, "missing mpeg4 vol"))?;
        validate_packet_vols(expected_vol, packet).map_err(map_vol_error)?;
        return Ok(packet.to_vec());
    }
    if !matches!(config.nal_length_size, 1 | 2 | 4) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "invalid nal_length_size"));
    }

    // Passe 1 : validation complète de chaque longueur NALU et calcul de la taille de sortie avant allocation.
    let mut total_len = if prepend_params { config.parameter_sets_annexb.len() } else { 0 };
    let mut pos = 0usize;
    let n = config.nal_length_size;
    while pos < packet.len() {
        let nal_len = read_nal_length(packet, pos, n)?;
        pos = pos.checked_add(n).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal pos overflow"))?;
        let end = pos.checked_add(nal_len).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal end overflow"))?;
        if end > packet.len() {
            return Err(Fail::new(ErrorCode::CorruptMedia, "nal length exceeds packet"));
        }
        if nal_len > 0 {
            total_len = total_len
                .checked_add(START_CODE.len())
                .and_then(|v| v.checked_add(nal_len))
                .ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "annexb size overflow"))?;
            if total_len > MAX_VIDEO_PACKET_LEN {
                return Err(Fail::new(ErrorCode::LimitExceeded, "annexb output limit"));
            }
        }
        pos = end;
    }

    if total_len == 0 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "empty annexb packet"));
    }

    // Passe 2 : allocation exacte et copie.
    let mut out = Vec::with_capacity(total_len);
    if prepend_params {
        out.extend_from_slice(&config.parameter_sets_annexb);
    }
    pos = 0;
    while pos < packet.len() {
        let nal_len = read_nal_length(packet, pos, n)?;
        pos += n;
        let end = pos + nal_len;
        if nal_len > 0 {
            out.extend_from_slice(&START_CODE);
            if let Some(nal) = packet.get(pos..end) {
                out.extend_from_slice(nal);
            } else {
                return Err(Fail::new(ErrorCode::CorruptMedia, "nal slice out of bounds"));
            }
        }
        pos = end;
    }
    Ok(out)
}

/// Paquets video d'un AVI. Si l'en-tete porte un `avcC`, ils sont prefixes par leur longueur (copie d'un MP4) ou deja
/// en Annex B : le premier paquet lisible decide pour tous les suivants, sauts compris.
pub struct AviPackets {
    /// `avcC` des paquets a convertir ; `None` : tout part tel quel.
    config: Option<CodecConfig>,
    undecided: bool,
    /// Les jeux de parametres restent a donner au decodeur (ouverture, saut).
    need_params: bool,
}

impl AviPackets {
    pub fn new(config: Option<CodecConfig>) -> AviPackets {
        AviPackets { config, undecided: true, need_params: true }
    }

    /// Apres un saut : le decodeur vide attend de nouveau les jeux de parametres.
    pub fn restart(&mut self) {
        self.need_params = true;
    }

    /// Rend en Annex B le paquet non vide `packet`, ou `None` s'il est abime : a sauter, la lecture continue.
    pub fn convert(&mut self, packet: Vec<u8>) -> Result<Option<Vec<u8>>, Fail> {
        if self.undecided && self.is_annexb(&packet)? {
            self.config = None;
        }
        let Some(config) = &self.config else { return Ok(Some(packet)) };
        match packet_to_annexb(config, &packet, false) {
            Ok(converted) => {
                self.undecided = false;
                if !std::mem::take(&mut self.need_params) {
                    return Ok(Some(converted));
                }
                packet_to_annexb(config, &packet, true).map(Some)
            }
            Err(fail) if fail.code == ErrorCode::CorruptMedia => Ok(None),
            Err(fail) => Err(fail),
        }
    }

    /// Aucun paquet ne commence par une unite d'un octet ou vide : `00 00 00 01` est toujours un code de depart, et
    /// `00 00 01` aussi si les longueurs tiennent sur moins de 4 octets. Sur 4 octets, `00 00 01 xx` peut etre une
    /// longueur (256 a 511) : elle prime si toute la suite de longueurs tombe juste a la fin du paquet.
    fn is_annexb(&self, packet: &[u8]) -> Result<bool, Fail> {
        let Some(config) = &self.config else { return Ok(false) };
        if packet.starts_with(&START_CODE) {
            return Ok(true);
        }
        if !packet.starts_with(&START_CODE[1..]) {
            return Ok(false);
        }
        if config.nal_length_size < 4 {
            return Ok(true);
        }
        match packet_to_annexb(config, packet, false) {
            Ok(_) => Ok(false),
            Err(fail) if fail.code == ErrorCode::CorruptMedia => Ok(true),
            Err(fail) => Err(fail),
        }
    }
}

fn read_nal_length(packet: &[u8], pos: usize, n: usize) -> Result<usize, Fail> {
    if packet.len().saturating_sub(pos) < n {
        return Err(Fail::new(ErrorCode::CorruptMedia, "truncated nal length prefix"));
    }
    match n {
        1 => Ok(usize::from(*packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 1"))?)),
        2 => {
            let b0 = *packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 2"))?;
            let b1 = *packet.get(pos + 1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 2"))?;
            Ok(usize::from(u16::from_be_bytes([b0, b1])))
        }
        4 => {
            let b0 = *packet.get(pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b1 = *packet.get(pos + 1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b2 = *packet.get(pos + 2).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            let b3 = *packet.get(pos + 3).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "nal len 4"))?;
            Ok(u32::from_be_bytes([b0, b1, b2, b3]) as usize)
        }
        _ => Err(Fail::new(ErrorCode::CorruptMedia, "unsupported nal_length_size")),
    }
}

fn push_nal(out: &mut Vec<u8>, nal: &[u8], max_bytes: usize) -> Result<(), Fail> {
    let next_len = out
        .len()
        .checked_add(START_CODE.len())
        .and_then(|v| v.checked_add(nal.len()))
        .ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "annexb overflow"))?;
    if next_len > max_bytes {
        return Err(Fail::new(ErrorCode::LimitExceeded, "annexb limit"));
    }
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(nal);
    Ok(())
}

fn read_be_u16(data: &[u8], pos: &mut usize) -> Result<u16, Fail> {
    let b0 = *data.get(*pos).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 truncated"))?;
    let next = pos.checked_add(1).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 overflow"))?;
    let b1 = *data.get(next).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 truncated"))?;
    *pos = pos.checked_add(2).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "u16 overflow"))?;
    Ok(u16::from_be_bytes([b0, b1]))
}

fn take_slice<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], Fail> {
    let end = pos.checked_add(len).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "slice overflow"))?;
    let slice = data.get(*pos..end).ok_or_else(|| Fail::new(ErrorCode::CorruptMedia, "slice out of bounds"))?;
    *pos = end;
    Ok(slice)
}
