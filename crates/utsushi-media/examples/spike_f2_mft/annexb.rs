//! Conversion avcC (H.264) et hvcC (HEVC) vers flux elementaire Annex B.
//! Zéro `unsafe`, zéro panique, toutes les tailles sont verifiees avant allocation.

/// Code de depart Annex B sur 4 octets.
const START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

/// Taille maximale d'un paquet converti (16 Mio, cf. docs/LOT-FORMATS.md section 4.1).
pub const MAX_PACKET_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone)]
pub struct CodecConfig {
    pub codec: VideoCodec,
    /// Longueur en octets du prefixe de taille NALU dans les paquets (1, 2 ou 4).
    pub nal_length_size: usize,
    /// Jeux de parametres (SPS/PPS pour H.264 ; VPS/SPS/PPS pour HEVC) deja formates en Annex B.
    pub parameter_sets_annexb: Vec<u8>,
}

/// Analyse un bloc `avcC` (ISO/IEC 14496-15) et produit les SPS/PPS en Annex B.
pub fn parse_avcc(data: &[u8]) -> Result<CodecConfig, String> {
    if data.len() < 7 {
        return Err("avcC trop court".into());
    }
    if *data.first().ok_or("avcC vide")? != 1 {
        return Err("version avcC inconnue".into());
    }
    let length_size_minus_one = (*data.get(4).ok_or("avcC tronque")? & 0x03) as usize;
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(format!("taille longueur NALU avcC invalide: {nal_length_size}"));
    }

    let mut pos = 5usize;
    let num_sps = (*data.get(pos).ok_or("avcC sans num_sps")? & 0x1F) as usize;
    pos += 1;

    let mut annexb = Vec::new();
    for _ in 0..num_sps {
        let len = read_be_u16(data, &mut pos)? as usize;
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice)?;
    }

    let num_pps = *data.get(pos).ok_or("avcC sans num_pps")? as usize;
    pos += 1;
    for _ in 0..num_pps {
        let len = read_be_u16(data, &mut pos)? as usize;
        let slice = take_slice(data, &mut pos, len)?;
        push_nal(&mut annexb, slice)?;
    }

    if annexb.is_empty() {
        return Err("avcC sans SPS/PPS".into());
    }
    Ok(CodecConfig { codec: VideoCodec::H264, nal_length_size, parameter_sets_annexb: annexb })
}

/// Analyse un bloc `hvcC` (ISO/IEC 14496-15) et produit les VPS/SPS/PPS en Annex B.
pub fn parse_hvcc(data: &[u8]) -> Result<CodecConfig, String> {
    if data.len() < 23 {
        return Err("hvcC trop court".into());
    }
    let length_size_minus_one = (*data.get(21).ok_or("hvcC tronque")? & 0x03) as usize;
    let nal_length_size = length_size_minus_one + 1;
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(format!("taille longueur NALU hvcC invalide: {nal_length_size}"));
    }

    let num_arrays = *data.get(22).ok_or("hvcC sans num_arrays")? as usize;
    let mut pos = 23usize;
    let mut annexb = Vec::new();

    for _ in 0..num_arrays {
        let _header = *data.get(pos).ok_or("hvcC array tronque")?;
        pos += 1;
        let num_nalus = read_be_u16(data, &mut pos)? as usize;
        for _ in 0..num_nalus {
            let len = read_be_u16(data, &mut pos)? as usize;
            let slice = take_slice(data, &mut pos, len)?;
            push_nal(&mut annexb, slice)?;
        }
    }

    if annexb.is_empty() {
        return Err("hvcC sans VPS/SPS/PPS".into());
    }
    Ok(CodecConfig { codec: VideoCodec::Hevc, nal_length_size, parameter_sets_annexb: annexb })
}

/// Convertit un paquet length-prefixed (MP4/MOV/MKV) en Annex B.
/// Si `prepend_params` est vrai (image cle ou debut de flux/seek), prefixe par les parameter sets.
pub fn packet_to_annexb(config: &CodecConfig, packet: &[u8], prepend_params: bool) -> Result<Vec<u8>, String> {
    if packet.len() > MAX_PACKET_BYTES {
        return Err("paquet depasse MAX_PACKET_BYTES".into());
    }
    let extra = if prepend_params { config.parameter_sets_annexb.len() } else { 0 };
    let cap = packet.len().saturating_add(extra).saturating_add(32).min(MAX_PACKET_BYTES);
    let mut out = Vec::with_capacity(cap);
    if prepend_params {
        out.extend_from_slice(&config.parameter_sets_annexb);
    }

    let mut pos = 0usize;
    let n = config.nal_length_size;
    while pos < packet.len() {
        if packet.len().saturating_sub(pos) < n {
            return Err("prefixe de longueur NALU tronque".into());
        }
        let nal_len = match n {
            1 => usize::from(*packet.get(pos).ok_or("nal len 1")?),
            2 => usize::from(u16::from_be_bytes([
                *packet.get(pos).ok_or("nal len 2a")?,
                *packet.get(pos + 1).ok_or("nal len 2b")?,
            ])),
            4 => u32::from_be_bytes([
                *packet.get(pos).ok_or("nal len 4a")?,
                *packet.get(pos + 1).ok_or("nal len 4b")?,
                *packet.get(pos + 2).ok_or("nal len 4c")?,
                *packet.get(pos + 3).ok_or("nal len 4d")?,
            ]) as usize,
            _ => return Err("nal_length_size non gere".into()),
        };
        pos = pos.checked_add(n).ok_or("debordement pos NALU")?;
        if nal_len == 0 {
            continue;
        }
        let end = pos.checked_add(nal_len).ok_or("debordement fin NALU")?;
        let nal = packet.get(pos..end).ok_or("NALU tronque dans le paquet")?;
        push_nal(&mut out, nal)?;
        pos = end;
    }

    if out.is_empty() {
        return Err("paquet Annex B vide".into());
    }
    Ok(out)
}

fn push_nal(out: &mut Vec<u8>, nal: &[u8]) -> Result<(), String> {
    let next_len =
        out.len().checked_add(START_CODE.len()).and_then(|v| v.checked_add(nal.len())).ok_or("debordement")?;
    if next_len > MAX_PACKET_BYTES {
        return Err("sortie Annex B depasse MAX_PACKET_BYTES".into());
    }
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(nal);
    Ok(())
}

fn read_be_u16(data: &[u8], pos: &mut usize) -> Result<u16, String> {
    let b0 = *data.get(*pos).ok_or("u16 tronque")?;
    let b1 = *data.get(pos.checked_add(1).ok_or("debordement")?).ok_or("u16 tronque")?;
    *pos = pos.checked_add(2).ok_or("debordement")?;
    Ok(u16::from_be_bytes([b0, b1]))
}

fn take_slice<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = pos.checked_add(len).ok_or("debordement tranche")?;
    let slice = data.get(*pos..end).ok_or("tranche hors limites")?;
    *pos = end;
    Ok(slice)
}
