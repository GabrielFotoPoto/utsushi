//! Tests TDD de l'analyseur VOL MPEG-4 Part 2 et du type de VOP (`crates/utsushi-ipc/src/mpeg4.rs`, lot F.6b).

use utsushi_ipc::mpeg4::{
    MAX_VOL_SCAN_BYTES, VolError, VolInfo, VolReject, VopType, find_and_parse_vol, parse_vop_coding_type,
    validate_packet_vols,
};

/// Constructeur de flux binaire bit a bit pour fabriquer des VOL synthetiques (tests uniquement).
struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits_in_cur: 0 }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits_in_cur += 1;
            if self.bits_in_cur == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits_in_cur = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_in_cur > 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

#[derive(Clone)]
struct VolSpec {
    verid: u8,
    chroma_format: Option<u8>,
    shape: u8,
    time_inc_res: u16,
    width: u16,
    height: u16,
    interlaced: bool,
    sprite_enable: u8,
    not_8_bit: bool,
    bits_per_pixel: u8,
    qpel: bool,
    bad_marker: bool,
}

impl Default for VolSpec {
    fn default() -> Self {
        Self {
            verid: 2,
            chroma_format: Some(1), // 4:2:0
            shape: 0,               // rectangular
            time_inc_res: 30_000,
            width: 512,
            height: 272,
            interlaced: false,
            sprite_enable: 0,
            not_8_bit: false,
            bits_per_pixel: 8,
            qpel: false,
            bad_marker: false,
        }
    }
}

fn build_vol(spec: &VolSpec) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(0x01, 8); // video_object_type_indication (Simple/ASP)
    if spec.verid != 1 {
        bw.write_bits(1, 1); // is_object_layer_identifier
        bw.write_bits(u32::from(spec.verid), 4);
        bw.write_bits(1, 3); // priority
    } else {
        bw.write_bits(0, 1);
    }
    bw.write_bits(1, 4); // aspect_ratio_info = 1:1
    if let Some(chroma) = spec.chroma_format {
        bw.write_bits(1, 1); // vol_control_parameters
        bw.write_bits(u32::from(chroma), 2);
        bw.write_bits(0, 1); // low_delay
        bw.write_bits(0, 1); // vbv_parameters
    } else {
        bw.write_bits(0, 1);
    }
    bw.write_bits(u32::from(spec.shape), 2); // video_object_layer_shape
    bw.write_bits(u32::from(!spec.bad_marker), 1); // marker_bit
    bw.write_bits(u32::from(spec.time_inc_res), 16);
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(0, 1); // fixed_vop_rate
    if spec.shape == 0 {
        bw.write_bits(1, 1); // marker_bit
        bw.write_bits(u32::from(spec.width), 13);
        bw.write_bits(1, 1); // marker_bit
        bw.write_bits(u32::from(spec.height), 13);
        bw.write_bits(1, 1); // marker_bit
    }
    bw.write_bits(u32::from(spec.interlaced), 1);
    bw.write_bits(1, 1); // obmc_disable
    let sprite_bits = if spec.verid == 1 { 1 } else { 2 };
    bw.write_bits(u32::from(spec.sprite_enable), sprite_bits);
    if spec.sprite_enable == 1 || spec.sprite_enable == 2 {
        if spec.sprite_enable == 1 {
            // Static sprite : width(13)+m+height(13)+m+left(13)+m+top(13)+m
            for _ in 0..4 {
                bw.write_bits(16, 13);
                bw.write_bits(1, 1);
            }
        }
        // 6 bits warping_points + 2 bits accuracy + 1 bit brightness.
        bw.write_bits(0, 9);
        if spec.sprite_enable == 1 {
            bw.write_bits(0, 1); // low_latency_sprite_enable
        }
    }
    bw.write_bits(u32::from(spec.not_8_bit), 1);
    if spec.not_8_bit {
        bw.write_bits(5, 4); // quant_precision
        bw.write_bits(u32::from(spec.bits_per_pixel), 4);
    }
    bw.write_bits(0, 1); // quant_type
    if spec.verid != 1 {
        bw.write_bits(u32::from(spec.qpel), 1);
    }
    bw.write_bits(1, 1); // complexity_estimation_disable
    bw.write_bits(1, 1); // resync_marker_disable
    out.extend_from_slice(&bw.finish());
    out
}

#[test]
fn given_valid_vol_with_vos_vo_userdata_prefix_when_parsed_then_info_matches_and_supported() {
    let mut stream = Vec::new();
    // VOS + VO + UserData avant le VOL.
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB0, 0xF5]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB5, 0x0E, 0xCF]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB2, b'X', b'v', b'i', b'D', b'0', b'0', b'6', b'7']);
    stream.extend_from_slice(&build_vol(&VolSpec::default()));

    let info = find_and_parse_vol(&stream).expect("VOL valide");
    assert_eq!(info.width, 512);
    assert_eq!(info.height, 272);
    assert_eq!(info.chroma_format_idc, 1);
    assert_eq!(info.bits_per_pixel, 8);
    assert_eq!(info.shape, 0);
    assert!(!info.interlaced);
    assert!(!info.quarter_sample);
    assert!(!info.gmc);
    assert_eq!(info.validate_supported(), Ok(()));
}

#[test]
fn given_missing_or_beyond_scan_limit_or_truncated_or_contradictory_vol_then_malformed_error() {
    assert_eq!(find_and_parse_vol(&[]), Err(VolError::NotFound));
    assert_eq!(find_and_parse_vol(&[0x00, 0x00, 0x01, 0xB6, 0x00]), Err(VolError::NotFound));

    // Au-dela de la borne de recherche MAX_VOL_SCAN_BYTES.
    let mut far = vec![0xAA; MAX_VOL_SCAN_BYTES + 16];
    far.extend_from_slice(&build_vol(&VolSpec::default()));
    assert_eq!(find_and_parse_vol(&far), Err(VolError::NotFound));

    // Tronque a chaque longueur partielle.
    let valid = build_vol(&VolSpec::default());
    for cut in 4..valid.len() - 2 {
        assert_eq!(find_and_parse_vol(&valid[..cut]), Err(VolError::Truncated), "cut={cut}");
    }

    // Marker bit = 0 -> contradictoire.
    let bad_marker = build_vol(&VolSpec { bad_marker: true, ..Default::default() });
    assert_eq!(find_and_parse_vol(&bad_marker), Err(VolError::Malformed));

    // time_increment_resolution = 0 -> contradictoire.
    let zero_res = build_vol(&VolSpec { time_inc_res: 0, ..Default::default() });
    assert_eq!(find_and_parse_vol(&zero_res), Err(VolError::Malformed));
}

#[test]
fn given_unsupported_vol_features_when_validated_then_each_rejected_with_typed_reason() {
    // Dimensions nulles ou impaires.
    let zero_w = find_and_parse_vol(&build_vol(&VolSpec { width: 0, ..Default::default() })).unwrap();
    assert_eq!(zero_w.validate_supported(), Err(VolReject::InvalidDimensions));

    let odd_h = find_and_parse_vol(&build_vol(&VolSpec { height: 273, ..Default::default() })).unwrap();
    assert_eq!(odd_h.validate_supported(), Err(VolReject::InvalidDimensions));

    // Dimensions au-dessus de MAX_DIMENSION (via struct directe pour prouver la borne).
    let huge = VolInfo { width: utsushi_ipc::limits::MAX_DIMENSION + 2, ..zero_w };
    assert_eq!(huge.validate_supported(), Err(VolReject::DimensionsTooLarge));

    // QPel.
    let qpel = find_and_parse_vol(&build_vol(&VolSpec { qpel: true, ..Default::default() })).unwrap();
    assert!(qpel.quarter_sample);
    assert_eq!(qpel.validate_supported(), Err(VolReject::UnsupportedQpel));

    // GMC (sprite_enable = 2).
    let gmc = find_and_parse_vol(&build_vol(&VolSpec { sprite_enable: 2, ..Default::default() })).unwrap();
    assert!(gmc.gmc);
    assert_eq!(gmc.validate_supported(), Err(VolReject::UnsupportedGmc));

    // Static sprite (sprite_enable = 1).
    let sprite = find_and_parse_vol(&build_vol(&VolSpec { sprite_enable: 1, ..Default::default() })).unwrap();
    assert_eq!(sprite.validate_supported(), Err(VolReject::UnsupportedGmc));

    // Forme non rectangulaire.
    let non_rect = find_and_parse_vol(&build_vol(&VolSpec { shape: 1, ..Default::default() })).unwrap();
    assert_eq!(non_rect.validate_supported(), Err(VolReject::UnsupportedShape));

    // Precision != 8 bits.
    let ten_bit =
        find_and_parse_vol(&build_vol(&VolSpec { not_8_bit: true, bits_per_pixel: 10, ..Default::default() })).unwrap();
    assert_eq!(ten_bit.validate_supported(), Err(VolReject::UnsupportedBitDepth));

    // Chrominance != 4:2:0.
    let chroma_422 = find_and_parse_vol(&build_vol(&VolSpec { chroma_format: Some(2), ..Default::default() })).unwrap();
    assert_eq!(chroma_422.validate_supported(), Err(VolReject::UnsupportedChroma));

    // Entrelace refuse par defaut (MFT configuree en progressif uniquement).
    let interlaced = find_and_parse_vol(&build_vol(&VolSpec { interlaced: true, ..Default::default() })).unwrap();
    assert!(interlaced.interlaced);
    assert_eq!(interlaced.validate_supported(), Err(VolReject::UnsupportedInterlaced));
}

#[test]
fn given_repeated_vol_in_packet_when_identical_then_accepted_and_when_different_then_refused() {
    let base_bytes = build_vol(&VolSpec::default());
    let base = find_and_parse_vol(&base_bytes).unwrap();

    // Paquet sans VOL (juste un VOP) -> accepte.
    let vop_only = [0x00, 0x00, 0x01, 0xB6, 0x40, 0x11, 0x22];
    assert_eq!(validate_packet_vols(&base, &vop_only), Ok(()));

    // Paquet avec VOL repete identique suivi d'un VOP -> accepte.
    let mut same_pkt = base_bytes.clone();
    same_pkt.extend_from_slice(&vop_only);
    assert_eq!(validate_packet_vols(&base, &same_pkt), Ok(()));

    // Paquet avec VOL different (dimensions changees) -> refuse.
    let mut diff_dim = build_vol(&VolSpec { width: 640, height: 360, ..Default::default() });
    diff_dim.extend_from_slice(&vop_only);
    assert_eq!(validate_packet_vols(&base, &diff_dim), Err(VolError::Changed));

    // Paquet avec VOL different (QPel active en cours de flux) -> refuse.
    let mut diff_qpel = build_vol(&VolSpec { qpel: true, ..Default::default() });
    diff_qpel.extend_from_slice(&vop_only);
    assert_eq!(validate_packet_vols(&base, &diff_qpel), Err(VolError::Changed));
}

#[test]
fn given_vop_start_code_when_parsed_then_returns_exact_coding_type() {
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0xB6, 0x00]), Some(VopType::I));
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0xB6, 0x40]), Some(VopType::P));
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0xB6, 0x80]), Some(VopType::B));
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0xB6, 0xC0]), Some(VopType::S));

    // Precede d'un VOL.
    let mut with_vol = build_vol(&VolSpec::default());
    with_vol.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x12]);
    assert_eq!(parse_vop_coding_type(&with_vol), Some(VopType::I));

    // Absent ou tronque juste apres 00 00 01 B6.
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0xB6]), None);
    assert_eq!(parse_vop_coding_type(&[0x00, 0x00, 0x01, 0x20, 0x00]), None);
    assert_eq!(parse_vop_coding_type(&[]), None);
}
