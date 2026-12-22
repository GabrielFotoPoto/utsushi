//! Jeux de paramètres d'un flux (SPS, PPS, VPS), lus dans `avcC` ou `hvcC` puis suivis dans les paquets. Aucune entrée
//! n'est de confiance : toutes les lectures sont bornées.

use utsushi_ipc::packet::{MAX_CODEC_PRIVATE_LEN, nal_length_size_from_codec_private};
use utsushi_ipc::{Codec, ErrorCode, PixelFormat, h264, hevc};

/// Jeux de paramètres au plus dans un flux.
const MAX_SETS: usize = 64;

/// Peut-on commencer à décoder ici ?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    /// IDR : rien de ce qui suit ne dépend de ce qui précède, et tout ce qui précède s'affiche avant.
    Clean,
    /// BLA : pareil, mais les images qui la suivent et s'affichent avant elle peuvent être indécodables.
    Broken,
    /// Image ordinaire, ou image clé d'un groupe ouvert.
    Dependent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Parameters {
    pub codec: Codec,
    pub format: PixelFormat,
    /// Octets des longueurs qui précèdent chaque unité NAL.
    pub length_size: usize,
    /// Unités NAL complètes, triées par type : VPS, SPS, PPS.
    pub sets: Vec<Vec<u8>>,
}

impl Parameters {
    /// Lit l'en-tête du flux. Refuse ce que le rendu ne sait pas afficher, avant de créer le décodeur.
    pub(super) fn parse(codec: Codec, private: &[u8]) -> Result<Parameters, ErrorCode> {
        if private.len() > MAX_CODEC_PRIVATE_LEN {
            return Err(ErrorCode::LimitExceeded);
        }
        let (format, sets) = match codec {
            Codec::H264 => (h264_format(private)?, avcc_sets(private)),
            Codec::Hevc => (hevc_format(private)?, hvcc_sets(private)),
            _ => return Err(ErrorCode::UnsupportedFormat),
        };
        let length_size = nal_length_size_from_codec_private(codec, private).ok_or(ErrorCode::CorruptMedia)?;
        let empty = Parameters { codec, format, length_size, sets: Vec::new() };
        empty.with(&sets.ok_or(ErrorCode::CorruptMedia)?)
    }

    /// Les mêmes, avec ceux du paquet `data` s'ils sont nouveaux ; `None` si rien ne change.
    pub(super) fn updated_by(&self, data: &[u8]) -> Result<Option<Parameters>, ErrorCode> {
        let found: Vec<&[u8]> = nals(data, self.length_size).filter(|nal| self.is_parameter_set(nal)).collect();
        if found.iter().all(|nal| self.sets.iter().any(|known| known == nal)) {
            return Ok(None);
        }
        self.with(&found).map(Some)
    }

    /// Chaque jeu de `found` remplace son homonyme : même type et même identifiant.
    fn with(&self, found: &[&[u8]]) -> Result<Parameters, ErrorCode> {
        let mut sets = self.sets.clone();
        // Les plus récents d'abord, dans leur ordre.
        let mut seen = Vec::new();
        for nal in found.iter().rev().filter(|nal| self.is_parameter_set(nal)) {
            let id = self.set_id(nal).ok_or(ErrorCode::CorruptMedia)?;
            // Répété dans `found`, seul le dernier compte.
            if seen.contains(&(self.nal_type(nal), id)) {
                continue;
            }
            seen.push((self.nal_type(nal), id));
            sets.retain(|old| (self.nal_type(old), self.set_id(old)) != (self.nal_type(nal), Some(id)));
            sets.insert(0, nal.to_vec());
            if sets.len() > MAX_SETS || sets.iter().map(Vec::len).sum::<usize>() > MAX_CODEC_PRIVATE_LEN {
                return Err(ErrorCode::LimitExceeded);
            }
        }
        sets.sort_by_key(|nal| self.nal_type(nal));
        let is_sps = |nal: &&Vec<u8>| self.nal_type(nal) == self.sps_type();
        let has_pps = sets.iter().any(|nal| self.nal_type(nal) == Some(self.sps_type().map_or(0, |sps| sps + 1)));
        if !sets.iter().any(|nal| is_sps(&nal)) || !has_pps {
            return Err(ErrorCode::CorruptMedia);
        }
        if self.codec == Codec::H264 {
            for sps in sets.iter().filter(is_sps) {
                check_h264(h264::sps_format(sps).map_err(|_| ErrorCode::CorruptMedia)?)?;
            }
        }
        Ok(Parameters { sets, ..self.clone() })
    }

    /// Les mêmes, sans les SPS plus anciens que le dernier reçu.
    pub(super) fn with_latest_sps_only(&self) -> Parameters {
        let mut has_sps = false;
        let is_kept = |nal: &&Vec<u8>| self.nal_type(nal) != self.sps_type() || !std::mem::replace(&mut has_sps, true);
        Parameters { sets: self.sets.iter().filter(is_kept).cloned().collect(), ..self.clone() }
    }

    /// Images à retenir pour les rendre dans l'ordre d'affichage. Un SPS illisible ici laisse la valeur la plus sûre.
    pub(super) fn reorder_depth(&self) -> usize {
        let depth = |sps: &Vec<u8>| match self.codec {
            Codec::H264 => h264::reorder_depth(sps),
            _ => hevc::reorder_depth(sps),
        };
        let sps = self.sets.iter().filter(|nal| self.nal_type(nal) == self.sps_type());
        sps.map(|sps| depth(sps).unwrap_or(h264::MAX_REORDER)).max().unwrap_or(h264::MAX_REORDER)
    }

    /// Ce que la première image du paquet permet, d'après le type de ses unités.
    pub(super) fn entry(&self, data: &[u8]) -> Entry {
        let entry = |nal| match (self.codec, self.nal_type(nal)?) {
            (Codec::H264, 5) | (Codec::Hevc, 19 | 20) => Some(Entry::Clean),
            (Codec::Hevc, 16..=18) => Some(Entry::Broken),
            _ => None,
        };
        nals(data, self.length_size).find_map(entry).unwrap_or(Entry::Dependent)
    }

    /// Identifiant d'un jeu de paramètres parmi ceux de son type.
    fn set_id(&self, nal: &[u8]) -> Option<u32> {
        // Place de l'identifiant, un entier Exp-Golomb, sauf pour les VPS et SPS de HEVC.
        let start = match (self.codec, self.nal_type(nal)?) {
            (Codec::H264, 7) => 4,
            (Codec::H264, _) => 1,
            (_, 32) => return nal.get(2).map(|byte| u32::from(byte >> 4)),
            (_, 33) => return hevc::sps_id(nal).ok(),
            _ => 2,
        };
        let body = nal.get(start..).filter(|body| !body.is_empty())?;
        let bits = body.iter().chain(&[0; 4]).take(4).fold(0, |bits, byte| (bits << 8) | u32::from(*byte));
        let zeros = bits.leading_zeros();
        (zeros <= 8).then(|| (bits >> (31 - 2 * zeros)) - 1)
    }

    fn sps_type(&self) -> Option<u8> {
        Some(if self.codec == Codec::H264 { 7 } else { 33 })
    }

    /// Seule la couche de base est affichée : celles d'un film stéréo (MV-HEVC) sont ignorées.
    fn is_parameter_set(&self, nal: &[u8]) -> bool {
        let is_h264 = self.codec == Codec::H264;
        let is_base_layer = is_h264 || matches!(nal, [first, second, ..] if first & 1 == 0 && second >> 3 == 0);
        let kinds = if is_h264 { 7..=8 } else { 32..=34 };
        is_base_layer && self.nal_type(nal).is_some_and(|kind| kinds.contains(&kind))
    }

    fn nal_type(&self, nal: &[u8]) -> Option<u8> {
        let header = nal.first()?;
        Some(if self.codec == Codec::H264 { header & 0x1F } else { (header >> 1) & 0x3F })
    }
}

fn check_h264(format: h264::SpsFormat) -> Result<(), ErrorCode> {
    if format.is_high_bit_depth() {
        Err(ErrorCode::UnsupportedBitDepth)
    } else if format.chroma_format_idc != 1 {
        Err(ErrorCode::UnsupportedChroma)
    } else {
        Ok(())
    }
}

/// Même priorité que la sonde : la profondeur de tous les SPS d'abord, puis la chrominance.
fn h264_format(avcc: &[u8]) -> Result<PixelFormat, ErrorCode> {
    let mut formats = h264::avcc_sps_formats(avcc).map_err(|_| ErrorCode::CorruptMedia)?;
    formats.sort_by_key(|format| !format.is_high_bit_depth());
    formats.into_iter().try_for_each(check_h264)?;
    Ok(PixelFormat::Nv12)
}

fn hevc_format(hvcc: &[u8]) -> Result<PixelFormat, ErrorCode> {
    let format = hevc::hvcc_format(hvcc).map_err(|_| ErrorCode::CorruptMedia)?;
    if format.is_nv12() {
        Ok(PixelFormat::Nv12)
    } else if format.is_main10_420() {
        Ok(PixelFormat::P010)
    } else if format.chroma_format_idc != 1 {
        Err(ErrorCode::UnsupportedChroma)
    } else {
        Err(ErrorCode::UnsupportedBitDepth)
    }
}

/// Prend `count` octets au début de `data`.
fn take<'a>(data: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (head, rest) = data.split_at_checked(count)?;
    *data = rest;
    Some(head)
}

/// Prend une unité NAL précédée de sa longueur sur `size` octets.
fn take_nal<'a>(data: &mut &'a [u8], size: usize) -> Option<&'a [u8]> {
    let len = take(data, size)?.iter().fold(0usize, |len, byte| (len << 8) | usize::from(*byte));
    take(data, len)
}

fn avcc_sets(avcc: &[u8]) -> Option<Vec<&[u8]>> {
    let mut data = avcc.get(5..)?;
    let mut sets = Vec::new();
    for mask in [0x1F, 0xFF] {
        for _ in 0..take(&mut data, 1)?[0] & mask {
            sets.push(take_nal(&mut data, 2)?);
        }
    }
    Some(sets)
}

fn hvcc_sets(hvcc: &[u8]) -> Option<Vec<&[u8]>> {
    let mut data = hvcc.get(22..)?;
    let mut sets = Vec::new();
    for _ in 0..take(&mut data, 1)?[0] {
        let header = take(&mut data, 3)?;
        for _ in 0..u16::from_be_bytes([header[1], header[2]]) {
            sets.push(take_nal(&mut data, 2)?);
        }
    }
    Some(sets)
}

/// Les unités NAL d'un paquet ; s'arrête à la première longueur fausse.
fn nals(mut data: &[u8], length_size: usize) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || take_nal(&mut data, length_size))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Main 640 x 360, 4 images de référence, sans informations d'affichage.
    const SPS: [u8; 9] = [0x67, 77, 0, 30, 0xF4, 0x05, 0x01, 0x7F, 0xCA];
    const PPS: [u8; 4] = [0x68, 0xEE, 0x3C, 0x80];

    fn avcc(sps: &[&[u8]], pps: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![1, 77, 0, 30, 0xFF, 0xE0 | sps.len() as u8];
        let push = |out: &mut Vec<u8>, sets: &[&[u8]]| {
            for set in sets {
                out.extend_from_slice(&(set.len() as u16).to_be_bytes());
                out.extend_from_slice(set);
            }
        };
        push(&mut out, sps);
        out.push(pps.len() as u8);
        push(&mut out, pps);
        out
    }

    fn packet(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter().flat_map(|nal| [&(nal.len() as u32).to_be_bytes(), *nal].concat()).collect()
    }

    #[test]
    fn the_sets_of_an_avcc_are_read_in_order() {
        let parameters = Parameters::parse(Codec::H264, &avcc(&[&SPS], &[&PPS])).unwrap();
        assert_eq!((parameters.format, parameters.length_size), (PixelFormat::Nv12, 4));
        assert_eq!(parameters.sets, [SPS.to_vec(), PPS.to_vec()]);
        assert!(parameters.reorder_depth() <= h264::MAX_REORDER);
    }

    #[test]
    fn an_incomplete_or_undecodable_header_is_refused_with_its_cause() {
        let parse = |bytes: &[u8]| Parameters::parse(Codec::H264, bytes).map(drop);
        let whole = avcc(&[&SPS], &[&PPS]);
        for cut in 0..whole.len() {
            assert_eq!(parse(&whole[..cut]), Err(ErrorCode::CorruptMedia), "{cut}");
        }
        assert_eq!(parse(&avcc(&[&SPS], &[])), Err(ErrorCode::CorruptMedia));
        assert_eq!(parse(&avcc(&[], &[&PPS])), Err(ErrorCode::CorruptMedia));
        // High 10, puis High 4:2:2 en 8 bits.
        assert_eq!(parse(&avcc(&[&[0x67, 110, 0, 40, 0xA6, 0xC0]], &[&PPS])), Err(ErrorCode::UnsupportedBitDepth));
        assert_eq!(parse(&avcc(&[&[0x67, 122, 0, 40, 0xBC, 0xC0]], &[&PPS])), Err(ErrorCode::UnsupportedChroma));
        assert_eq!(Parameters::parse(Codec::Av1, &whole).map(drop), Err(ErrorCode::UnsupportedFormat));
        assert_eq!(parse(&vec![1; MAX_CODEC_PRIVATE_LEN + 1]), Err(ErrorCode::LimitExceeded));
    }

    #[test]
    fn the_sets_of_a_packet_replace_those_of_the_same_type() {
        let parameters = Parameters::parse(Codec::H264, &avcc(&[&SPS], &[&PPS])).unwrap();
        let slice = [0x65, 0x88];
        assert_eq!(parameters.updated_by(&packet(&[&slice])), Ok(None));
        assert_eq!(parameters.updated_by(&packet(&[&SPS, &PPS, &slice])), Ok(None));
        let other = [0x68, 0xCE, 0x3C, 0x80];
        let updated = parameters.updated_by(&packet(&[&other, &slice])).unwrap().unwrap();
        assert_eq!(updated.sets, [SPS.to_vec(), other.to_vec()]);
        let unsupported = [0x67, 110, 0, 40, 0xA6, 0xC0];
        assert_eq!(parameters.updated_by(&packet(&[&unsupported])), Err(ErrorCode::UnsupportedBitDepth));
        let pps = |id: u16| {
            let [high, low] = ((id + 1) << (15 - 2 * (id + 1).ilog2())).to_be_bytes();
            [0x68, high, low]
        };
        let many: Vec<[u8; 3]> = (0..=MAX_SETS as u16).map(pps).collect();
        let many: Vec<&[u8]> = many.iter().map(<[u8; 3]>::as_slice).collect();
        assert_eq!(parameters.updated_by(&packet(&many)), Err(ErrorCode::LimitExceeded));
    }

    #[test]
    fn a_set_only_replaces_the_one_with_its_identifier() {
        // PPS 0 et PPS 1.
        let second = [0x68, 0x4E, 0x3C, 0x80];
        let parameters = Parameters::parse(Codec::H264, &avcc(&[&SPS], &[&PPS, &second])).unwrap();
        let other = [0x68, 0x4F, 0x3C, 0x80];
        let updated = parameters.updated_by(&packet(&[&other])).unwrap().unwrap();
        assert_eq!(updated.sets, [SPS.to_vec(), other.to_vec(), PPS.to_vec()]);
        // Un SPS aussi : les PPS qu'un paquet ne répète pas servent encore.
        let mut sps = SPS;
        sps[3] = 31;
        let updated = parameters.updated_by(&packet(&[&sps, &PPS])).unwrap().unwrap();
        assert_eq!(updated.sets, [sps.to_vec(), PPS.to_vec(), second.to_vec()]);
        let updated = parameters.updated_by(&packet(&[&SPS, &other])).unwrap().unwrap();
        assert_eq!(updated.sets, [SPS.to_vec(), other.to_vec(), PPS.to_vec()]);
        let next = [0x67, 77, 0, 30, 0x5D, 0x01, 0x40, 0x5F, 0xF2, 0x80];
        let updated = parameters.updated_by(&packet(&[&next])).unwrap().unwrap();
        assert_eq!(updated.sets[..2], [next.to_vec(), SPS.to_vec()]);
        assert_eq!(updated.with_latest_sps_only().sets, [next.to_vec(), PPS.to_vec(), second.to_vec()]);
        // Répété dans un même paquet, le dernier l'emporte.
        let updated = parameters.updated_by(&packet(&[&SPS, &sps])).unwrap().unwrap();
        assert_eq!(updated.sets[0], sps.to_vec());
    }

    #[test]
    fn the_other_layers_of_a_stereo_film_are_ignored() {
        let hevc = Parameters { codec: Codec::Hevc, format: PixelFormat::Nv12, length_size: 4, sets: Vec::new() };
        // SPS de la couche 1 : son champ de sous-couches vaut 7, réservé à ces couches.
        assert_eq!(hevc.updated_by(&packet(&[&[66, 9, 0x0F, 0x80]])), Ok(None));
        assert!(hevc.updated_by(&packet(&[&[66, 1, 0x0F, 0x80]])).is_err());
    }

    #[test]
    fn a_packet_tells_whether_decoding_can_start_there() {
        let parameters = Parameters::parse(Codec::H264, &avcc(&[&SPS], &[&PPS])).unwrap();
        assert_eq!(parameters.entry(&packet(&[&SPS, &[0x65, 0x88]])), Entry::Clean);
        assert_eq!(parameters.entry(&packet(&[&[0x41, 0x9A]])), Entry::Dependent);
        assert_eq!(parameters.entry(&[0, 0, 0, 200, 0x65]), Entry::Dependent, "unité coupée");
        let hevc = Parameters { codec: Codec::Hevc, ..parameters };
        for (kind, entry) in [(1u8, Entry::Dependent), (16, Entry::Broken), (19, Entry::Clean), (21, Entry::Dependent)]
        {
            assert_eq!(hevc.entry(&packet(&[&[kind << 1, 1]])), entry, "{kind}");
        }
    }
}
