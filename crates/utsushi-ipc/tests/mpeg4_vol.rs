//! Tests TDD de l'analyseur VOL MPEG-4 Part 2 et de l'en-tete VOP (`crates/utsushi-ipc/src/mpeg4.rs`, lot F.6b),
//! incluant les vrais en-tetes produits par `libxvid` et l'encodeur `mpeg4` de FFmpeg compares a `ffprobe`.

use utsushi_ipc::mpeg4::{
    MAX_VOL_SCAN_BYTES, VolError, VolInfo, VolReject, VopHeader, VopType, find_and_parse_vol, parse_vop_header,
    validate_packet_vols,
};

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

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
}

#[derive(Clone)]
struct VolSpec {
    verid: Option<u8>,
    extended_par: Option<(u8, u8)>,
    chroma_format: Option<u8>,
    vbv: bool,
    shape: u8,
    time_inc_res: u16,
    fixed_vop_inc: Option<u16>,
    width: u16,
    height: u16,
    interlaced: bool,
    sprite_enable: u8,
    not_8_bit: bool,
    bits_per_pixel: u8,
    quant_matrix: Option<Vec<u8>>,
    qpel: bool,
    bad_marker: bool,
    omit_tail: bool,
}

impl Default for VolSpec {
    fn default() -> Self {
        Self {
            verid: Some(2),
            extended_par: None,
            chroma_format: Some(1), // 4:2:0
            vbv: false,
            shape: 0, // rectangular
            time_inc_res: 30_000,
            fixed_vop_inc: None,
            width: 512,
            height: 272,
            interlaced: false,
            sprite_enable: 0,
            not_8_bit: false,
            bits_per_pixel: 8,
            quant_matrix: None,
            qpel: false,
            bad_marker: false,
            omit_tail: false,
        }
    }
}

fn build_vol(spec: &VolSpec) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    let eff_verid = spec.verid.unwrap_or(1);
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(0x11, 8); // video_object_type_indication (ASP)
    if let Some(v) = spec.verid {
        bw.write_bits(1, 1); // is_object_layer_identifier
        bw.write_bits(u32::from(v), 4);
        bw.write_bits(1, 3); // priority
    } else {
        bw.write_bits(0, 1);
    }
    if let Some((pw, ph)) = spec.extended_par {
        bw.write_bits(0x0F, 4);
        bw.write_bits(u32::from(pw), 8);
        bw.write_bits(u32::from(ph), 8);
    } else {
        bw.write_bits(1, 4); // aspect_ratio_info = 1:1
    }
    if let Some(chroma) = spec.chroma_format {
        bw.write_bits(1, 1); // vol_control_parameters
        bw.write_bits(u32::from(chroma), 2);
        bw.write_bits(0, 1); // low_delay
        bw.write_bits(u32::from(spec.vbv), 1);
        if spec.vbv {
            bw.write_bits(100, 15);
            bw.write_bits(1, 1);
            bw.write_bits(200, 15);
            bw.write_bits(1, 1);
            bw.write_bits(300, 15);
            bw.write_bits(1, 1);
            bw.write_bits(1, 3);
            bw.write_bits(50, 11);
            bw.write_bits(1, 1);
            bw.write_bits(60, 15);
            bw.write_bits(1, 1);
        }
    } else {
        bw.write_bits(0, 1);
    }
    bw.write_bits(u32::from(spec.shape), 2);
    bw.write_bits(u32::from(!spec.bad_marker), 1);
    bw.write_bits(u32::from(spec.time_inc_res), 16);
    bw.write_bits(1, 1);
    if let Some(fixed_inc) = spec.fixed_vop_inc {
        bw.write_bits(1, 1);
        let bits = if spec.time_inc_res <= 1 { 1 } else { 16 - (spec.time_inc_res - 1).leading_zeros() as u8 };
        bw.write_bits(u32::from(fixed_inc), bits);
    } else {
        bw.write_bits(0, 1);
    }
    if spec.shape == 0 {
        bw.write_bits(1, 1);
        bw.write_bits(u32::from(spec.width), 13);
        bw.write_bits(1, 1);
        bw.write_bits(u32::from(spec.height), 13);
        bw.write_bits(1, 1);
    }
    bw.write_bits(u32::from(spec.interlaced), 1);
    bw.write_bits(1, 1); // obmc_disable
    let sprite_bits = if eff_verid == 1 { 1 } else { 2 };
    bw.write_bits(u32::from(spec.sprite_enable), sprite_bits);
    if spec.sprite_enable == 1 || spec.sprite_enable == 2 {
        if spec.sprite_enable == 1 {
            for _ in 0..4 {
                bw.write_bits(16, 13);
                bw.write_bits(1, 1);
            }
        }
        bw.write_bits(0, 9);
        if spec.sprite_enable == 1 {
            bw.write_bits(0, 1);
        }
    }
    if eff_verid != 1 && spec.shape != 0 {
        bw.write_bits(1, 1); // sadct_disable
    }
    bw.write_bits(u32::from(spec.not_8_bit), 1);
    if spec.not_8_bit {
        bw.write_bits(5, 4);
        bw.write_bits(u32::from(spec.bits_per_pixel), 4);
    }
    if let Some(ref mat) = spec.quant_matrix {
        bw.write_bits(1, 1); // quant_type = 1
        bw.write_bits(1, 1); // load_intra_quant_mat = 1
        for &b in mat {
            bw.write_bits(u32::from(b), 8);
        }
        bw.write_bits(0, 8); // fin matrice
        bw.write_bits(0, 1); // load_nonintra_quant_mat = 0
    } else {
        bw.write_bits(0, 1);
    }
    if eff_verid != 1 {
        bw.write_bits(u32::from(spec.qpel), 1);
    }
    if !spec.omit_tail {
        bw.write_bits(1, 1); // complexity_estimation_disable
        bw.write_bits(1, 1); // resync_marker_disable
        bw.write_bits(0, 1); // data_partitioned
        if eff_verid != 1 {
            bw.write_bits(0, 1); // newpred_enable
            bw.write_bits(0, 1); // reduced_resolution_vop_enable
        }
        bw.write_bits(0, 1); // scalability
    }
    out.extend_from_slice(&bw.finish());
    out
}

fn build_vop(vol: &VolInfo, coding_type: u8, coded: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0xB6];
    let mut bw = BitWriter::new();
    bw.write_bits(u32::from(coding_type), 2);
    bw.write_bits(0, 1); // modulo_time_base = 0
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(1, vol.vop_time_increment_bits() as u8); // vop_time_increment
    bw.write_bits(1, 1); // marker_bit
    bw.write_bits(u32::from(coded), 1); // vop_coded
    out.extend_from_slice(&bw.finish());
    out
}

#[test]
fn given_valid_vol_with_vos_vo_userdata_par_vbv_fixed_rate_and_quant_mat_then_parsed() {
    let mut stream = Vec::new();
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB0, 0xF5]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB5, 0x09]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB2, b'X', b'v', b'i', b'D', b'0', b'0', b'6', b'7']);
    stream.extend_from_slice(&build_vol(&VolSpec {
        extended_par: Some((16, 15)),
        vbv: true,
        fixed_vop_inc: Some(1001),
        quant_matrix: Some(vec![8, 16, 19, 22]),
        ..Default::default()
    }));

    let info = find_and_parse_vol(&stream).expect("VOL complet valide");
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
fn given_missing_truncated_or_malformed_vol_or_unit_boundary_overflow_then_refused() {
    assert_eq!(find_and_parse_vol(&[]), Err(VolError::NotFound));
    assert_eq!(find_and_parse_vol(&[0x00, 0x00, 0x01, 0xB6, 0x00]), Err(VolError::NotFound));

    let mut far = vec![0xAA; MAX_VOL_SCAN_BYTES + 16];
    far.extend_from_slice(&build_vol(&VolSpec::default()));
    assert_eq!(find_and_parse_vol(&far), Err(VolError::NotFound));

    // Fin prematuree apres quarter_sample (Point 3) -> refusee (Truncated), meme suivie d'une autre unite (Point 4).
    let mut trunc_then_vop = build_vol(&VolSpec { omit_tail: true, ..Default::default() });
    // Coupe le dernier octet pour garantir que la fin obligatoire manque.
    trunc_then_vop.pop();
    trunc_then_vop.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0xFF, 0xFF, 0xFF, 0xFF]);
    assert_eq!(find_and_parse_vol(&trunc_then_vop), Err(VolError::Truncated));

    // Marker bit nul -> Malformed.
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec { bad_marker: true, ..Default::default() })),
        Err(VolError::Malformed)
    );
    // time_increment_resolution == 0 -> Malformed.
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec { time_inc_res: 0, ..Default::default() })),
        Err(VolError::Malformed)
    );
    // fixed_vop_time_increment hors plage (0 ou >= resolution, Point 7) -> Malformed.
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec { fixed_vop_inc: Some(0), ..Default::default() })),
        Err(VolError::Malformed)
    );
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec {
            time_inc_res: 1000,
            fixed_vop_inc: Some(1000),
            ..Default::default()
        })),
        Err(VolError::Malformed)
    );
    // PAR etendu nul -> Malformed.
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec { extended_par: Some((0, 1)), ..Default::default() })),
        Err(VolError::Malformed)
    );
}

#[test]
fn given_unsupported_vol_features_when_validated_then_each_rejected_with_typed_reason() {
    // Forme non rectangulaire refusee des sa lecture (Point 3).
    assert_eq!(
        find_and_parse_vol(&build_vol(&VolSpec { shape: 1, ..Default::default() })),
        Err(VolError::Rejected(VolReject::UnsupportedShape))
    );

    let zero_w = find_and_parse_vol(&build_vol(&VolSpec { width: 0, ..Default::default() })).unwrap();
    assert_eq!(zero_w.validate_supported(), Err(VolReject::InvalidDimensions));

    let odd_h = find_and_parse_vol(&build_vol(&VolSpec { height: 273, ..Default::default() })).unwrap();
    assert_eq!(odd_h.validate_supported(), Err(VolReject::InvalidDimensions));

    let mut huge = zero_w.clone();
    huge.width = utsushi_ipc::limits::MAX_DIMENSION + 2;
    assert_eq!(huge.validate_supported(), Err(VolReject::DimensionsTooLarge));

    let qpel = find_and_parse_vol(&build_vol(&VolSpec { qpel: true, ..Default::default() })).unwrap();
    assert_eq!(qpel.validate_supported(), Err(VolReject::UnsupportedQpel));

    let gmc = find_and_parse_vol(&build_vol(&VolSpec { sprite_enable: 2, ..Default::default() })).unwrap();
    assert_eq!(gmc.validate_supported(), Err(VolReject::UnsupportedGmc));

    let sprite = find_and_parse_vol(&build_vol(&VolSpec { sprite_enable: 1, ..Default::default() })).unwrap();
    assert_eq!(sprite.validate_supported(), Err(VolReject::UnsupportedGmc));

    let ten_bit =
        find_and_parse_vol(&build_vol(&VolSpec { not_8_bit: true, bits_per_pixel: 10, ..Default::default() })).unwrap();
    assert_eq!(ten_bit.validate_supported(), Err(VolReject::UnsupportedBitDepth));

    let chroma_422 = find_and_parse_vol(&build_vol(&VolSpec { chroma_format: Some(2), ..Default::default() })).unwrap();
    assert_eq!(chroma_422.validate_supported(), Err(VolReject::UnsupportedChroma));

    let interlaced = find_and_parse_vol(&build_vol(&VolSpec { interlaced: true, ..Default::default() })).unwrap();
    assert_eq!(interlaced.validate_supported(), Err(VolReject::UnsupportedInterlaced));
}

#[test]
fn given_two_vols_with_different_fixed_rate_or_quant_matrix_or_same_packet_then_changed_detected() {
    let base_bytes =
        build_vol(&VolSpec { fixed_vop_inc: Some(1001), quant_matrix: Some(vec![8, 16]), ..Default::default() });
    let base = find_and_parse_vol(&base_bytes).unwrap();

    // Point 2 : meme dimensions/flags mais cadence fixe ou matrice differente -> refus (Changed).
    let diff_rate =
        build_vol(&VolSpec { fixed_vop_inc: Some(1000), quant_matrix: Some(vec![8, 16]), ..Default::default() });
    assert_eq!(validate_packet_vols(&base, &diff_rate), Err(VolError::Changed));

    let diff_mat =
        build_vol(&VolSpec { fixed_vop_inc: Some(1001), quant_matrix: Some(vec![8, 24]), ..Default::default() });
    assert_eq!(validate_packet_vols(&base, &diff_mat), Err(VolError::Changed));

    // Point 4 : deux VOL differents dans le meme paquet -> refus par find_and_parse_vol et validate_packet_vols.
    let mut two_diff = base_bytes.clone();
    two_diff.extend_from_slice(&diff_mat);
    assert_eq!(find_and_parse_vol(&two_diff), Err(VolError::Changed));
    assert_eq!(validate_packet_vols(&base, &two_diff), Err(VolError::Changed));

    // Deux VOL identiques dans le meme paquet -> acceptes.
    let mut two_same = base_bytes.clone();
    two_same.extend_from_slice(&base_bytes);
    assert_eq!(find_and_parse_vol(&two_same).unwrap(), base);
    assert_eq!(validate_packet_vols(&base, &two_same), Ok(()));
}

#[test]
fn given_vop_headers_when_parsed_then_nvop_type_i_is_never_keyframe() {
    let vol = find_and_parse_vol(&build_vol(&VolSpec::default())).unwrap();

    let vop_i = parse_vop_header(&vol, &build_vop(&vol, 0, true)).unwrap();
    assert_eq!(vop_i, VopHeader { coding_type: VopType::I, coded: true });
    assert!(vop_i.is_keyframe());

    // Point 1 : N-VOP de type I (vop_coded = 0) ne doit JAMAIS passer pour une image cle.
    let nvop_i = parse_vop_header(&vol, &build_vop(&vol, 0, false)).unwrap();
    assert_eq!(nvop_i, VopHeader { coding_type: VopType::I, coded: false });
    assert!(!nvop_i.is_keyframe());

    let vop_p = parse_vop_header(&vol, &build_vop(&vol, 1, true)).unwrap();
    assert_eq!(vop_p, VopHeader { coding_type: VopType::P, coded: true });
    assert!(!vop_p.is_keyframe());

    let vop_b = parse_vop_header(&vol, &build_vop(&vol, 2, true)).unwrap();
    assert_eq!(vop_b, VopHeader { coding_type: VopType::B, coded: true });
    assert!(!vop_b.is_keyframe());

    let vop_s = parse_vop_header(&vol, &build_vop(&vol, 3, true)).unwrap();
    assert_eq!(vop_s, VopHeader { coding_type: VopType::S, coded: true });
    assert!(!vop_s.is_keyframe());
}

/// Verification sur les vrais en-tetes produits par `libxvid` et l'encodeur `mpeg4` de FFmpeg 9.1
/// (`512x272`, `yuv420p`, `30000/1001` fps), compares champ par champ a `ffprobe`.
#[test]
fn given_real_libxvid_and_ffmpeg_mpeg4_headers_when_parsed_then_all_fields_match_ffprobe() {
    // 1. libxvid ASP base (512x272, 4:2:0, 8 bits, progressif, sans QPel/GMC).
    let libxvid_base = decode_hex(
        "000001b0f5000001b509000001000000012008bc040685d4c307d31004221463000001b244697658353033623133393370",
    );
    let v = find_and_parse_vol(&libxvid_base).expect("libxvid-base");
    assert_eq!((v.width, v.height, v.chroma_format_idc, v.bits_per_pixel), (512, 272, 1, 8));
    assert!(!v.interlaced && !v.quarter_sample && !v.gmc);
    assert_eq!(v.validate_supported(), Ok(()));

    // 2. libxvid QPel.
    let libxvid_qpel = decode_hex(
        "000001b0f5000001b509000001000000012008ca78080d8ba9860fa620084428707f000001b25876694430303734000001b610001843e16c",
    );
    let v = find_and_parse_vol(&libxvid_qpel).expect("libxvid-qpel");
    assert_eq!((v.width, v.height), (512, 272));
    assert!(v.quarter_sample && !v.gmc && !v.interlaced);
    assert_eq!(v.validate_supported(), Err(VolReject::UnsupportedQpel));
    assert!(parse_vop_header(&v, &libxvid_qpel).unwrap().is_keyframe());

    // 3. libxvid GMC.
    let libxvid_gmc =
        decode_hex("000001b0f5000001b509000001000000012008ca78080d8ba9860fa62008442c1e183f000001b25876694430303734");
    let v = find_and_parse_vol(&libxvid_gmc).expect("libxvid-gmc");
    assert_eq!((v.width, v.height), (512, 272));
    assert!(v.gmc && !v.quarter_sample && !v.interlaced);
    assert_eq!(v.validate_supported(), Err(VolReject::UnsupportedGmc));

    // 4. ffmpeg mpeg4 ASP base (verid=5 herite du Visual Object 00 00 01 B5 A9 13 !).
    let mpeg4_base = decode_hex(
        "000001b0f1000001b5a913000001000000012008d48d0ba98510042214103f000001b24c61766336332e32342e313030000001b3001007000001b61000182360",
    );
    let v = find_and_parse_vol(&mpeg4_base).expect("mpeg4-base");
    assert_eq!((v.width, v.height, v.verid), (512, 272, 5));
    assert!(!v.quarter_sample && !v.gmc && !v.interlaced);
    assert_eq!(v.validate_supported(), Ok(()));
    assert!(parse_vop_header(&v, &mpeg4_base).unwrap().is_keyframe());

    // 5. ffmpeg mpeg4 QPel (verid=5 herite du Visual Object B5 -> detecte quarter_sample = true !).
    let mpeg4_qpel =
        decode_hex("000001b0f1000001b5a913000001000000012008d48d8ba98510042214303f000001b24c61766336332e32342e313030");
    let v = find_and_parse_vol(&mpeg4_qpel).expect("mpeg4-qpel");
    assert_eq!((v.width, v.height, v.verid), (512, 272, 5));
    assert!(v.quarter_sample && !v.gmc && !v.interlaced);
    assert_eq!(v.validate_supported(), Err(VolReject::UnsupportedQpel));

    // 6. ffmpeg mpeg4 entrelace (interlaced = true).
    let mpeg4_interl =
        decode_hex("000001b001000001b58913000001000000012000c48d8ba9851004221c43000001b24c61766336332e32342e313030");
    let v = find_and_parse_vol(&mpeg4_interl).expect("mpeg4-interl");
    assert_eq!((v.width, v.height), (512, 272));
    assert!(v.interlaced && !v.quarter_sample && !v.gmc);
    assert_eq!(v.validate_supported(), Err(VolReject::UnsupportedInterlaced));
}

#[test]
fn given_complexity_estimation_method_1_with_verid_1_when_parsed_then_version2_flag_aligned() {
    // Point 1 : ISO/IEC 14496-2 6.2.3.1 -> en methode 1, version2_complexity_estimation_disable
    // est present meme quand verid == 1. Si saute a tort, resync_marker_disable=1 est lu comme
    // scalability=1 et provoque Truncated.
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(0x01, 8); // video_object_type_indication
    bw.write_bits(0, 1); // is_object_layer_identifier = 0 (verid = 1)
    bw.write_bits(1, 4); // aspect_ratio_info
    bw.write_bits(0, 1); // vol_control_parameters
    bw.write_bits(0, 2); // rectangular
    bw.write_bits(1, 1); // marker
    bw.write_bits(30_000, 16); // vop_time_increment_resolution
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // fixed_vop_rate
    bw.write_bits(1, 1); // marker
    bw.write_bits(512, 13); // width
    bw.write_bits(1, 1); // marker
    bw.write_bits(272, 13); // height
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // interlaced
    bw.write_bits(1, 1); // obmc_disable
    bw.write_bits(0, 1); // sprite_enable (1 bit car verid == 1)
    bw.write_bits(0, 1); // not_8_bit
    bw.write_bits(0, 1); // quant_type
    // complexity_estimation_disable = 0, method = 1 :
    bw.write_bits(0, 1);
    bw.write_bits(1, 2); // estimation_method = 1
    bw.write_bits(1, 1); // shape_complexity_estimation_disable = 1
    bw.write_bits(1, 1); // texture_set_1_disable = 1
    bw.write_bits(1, 1); // marker
    bw.write_bits(1, 1); // texture_set_2_disable = 1
    bw.write_bits(1, 1); // motion_comp_disable = 1
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // version2_complexity_estimation_disable = 0 (present meme pour verid == 1)
    bw.write_bits(0b01, 2); // sadct=0, quarterpel=1
    // Fin du VOL : si les 3 bits precedents sont sautes, `quarterpel=1` tombe dans scalability=1 -> Truncated.
    bw.write_bits(0, 1); // resync_marker_disable = 0
    bw.write_bits(0, 1); // data_partitioned = 0
    bw.write_bits(0, 1); // scalability = 0
    out.extend_from_slice(&bw.finish());

    let vol = find_and_parse_vol(&out).expect("method 1 avec verid 1 doit rester aligne");
    assert_eq!((vol.width, vol.height, vol.verid), (512, 272, 1));
    assert_eq!(vol.validate_supported(), Ok(()));
}

#[test]
fn given_b5_with_verid_5_then_b5_without_identifier_then_vol_inherits_verid_1() {
    // Point 2 : un B5 sans is_visual_object_identifier (= 0) remet la version heritee a 1.
    let mut stream = Vec::new();
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB5, 0xA9, 0x13]); // B5 verid = 5
    stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB5, 0x09]); // B5 sans identifiant -> verid = 1
    stream.extend_from_slice(&build_vol(&VolSpec { verid: None, ..Default::default() }));

    let vol = find_and_parse_vol(&stream).expect("VOL heritant de verid = 1");
    assert_eq!(vol.verid, 1);
    assert_eq!((vol.width, vol.height), (512, 272));
}

#[test]
fn given_64kib_packet_of_identical_vols_when_parsed_and_validated_then_succeeds() {
    // Point 3 : un paquet de 64 Kio rempli de VOL identiques est parcouru en un seul passage lineaire.
    let single = build_vol(&VolSpec::default());
    let base = find_and_parse_vol(&single).unwrap();
    let mut big = Vec::with_capacity(MAX_VOL_SCAN_BYTES);
    while big.len() + single.len() <= MAX_VOL_SCAN_BYTES {
        big.extend_from_slice(&single);
    }
    assert!(big.len() > 60_000);
    let parsed = find_and_parse_vol(&big).expect("64 Kio de VOL identiques");
    assert!(parsed.same_stream_params(&base));
    assert_eq!(validate_packet_vols(&base, &big), Ok(()));
}

#[test]
fn given_xvid_1fps_fixed_vop_time_increment_1_over_1_when_parsed_then_accepted() {
    // Point 4 : Xvid peut ecrire resolution=1, fixed_vop_time_increment=1 (1 image/s).
    let vol_bytes = build_vol(&VolSpec { time_inc_res: 1, fixed_vop_inc: Some(1), ..Default::default() });
    let vol = find_and_parse_vol(&vol_bytes).expect("1/1 fps Xvid accepte");
    assert_eq!(vol.vop_time_increment_resolution, 1);
    assert_eq!(vol.validate_supported(), Ok(()));
}

#[test]
fn given_truncated_quant_matrix_when_parsed_then_exact_truncated_error() {
    // Point 5 : matrice de quantification intra tronquee avant le marqueur 0 (ou les 64 octets).
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1);
    bw.write_bits(0x11, 8);
    bw.write_bits(1, 1);
    bw.write_bits(2, 4);
    bw.write_bits(1, 3);
    bw.write_bits(1, 4);
    bw.write_bits(0, 1);
    bw.write_bits(0, 2);
    bw.write_bits(1, 1);
    bw.write_bits(30_000, 16);
    bw.write_bits(1, 1);
    bw.write_bits(0, 1);
    bw.write_bits(1, 1);
    bw.write_bits(512, 13);
    bw.write_bits(1, 1);
    bw.write_bits(272, 13);
    bw.write_bits(1, 1);
    bw.write_bits(0, 1);
    bw.write_bits(1, 1);
    bw.write_bits(0, 2);
    bw.write_bits(0, 1);
    bw.write_bits(1, 1); // quant_type = 1
    bw.write_bits(1, 1); // load_intra_quant_mat = 1
    bw.write_bits(8, 8);
    bw.write_bits(16, 8);
    bw.write_bits(19, 8);
    // Fin brutale de l'unite sans 0 ni 64 octets.
    out.extend_from_slice(&bw.finish());

    assert_eq!(find_and_parse_vol(&out), Err(VolError::Truncated));
}

#[test]
fn given_overlapping_start_codes_000001_00_000120_when_parsed_or_validated_then_changed_and_no_panic() {
    // Point 1 : 00 00 01 00 (VO) chevauche 00 00 01 20 (VOL) sur le dernier 00.
    let base_bytes = build_vol(&VolSpec::default());
    let base = find_and_parse_vol(&base_bytes).unwrap();
    let diff_bytes = build_vol(&VolSpec { qpel: true, ..Default::default() });
    // Construire base + 00 00 01 00 00 01 20 <corps diff> (le 00 de VO est le 1er 00 du start code VOL).
    let mut overlapping = base_bytes.clone();
    overlapping.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x20]);
    overlapping.extend_from_slice(&diff_bytes[4..]);

    assert_eq!(find_and_parse_vol(&overlapping), Err(VolError::Changed));
    assert_eq!(validate_packet_vols(&base, &overlapping), Err(VolError::Changed));

    // Aucune panique sur des suites de start codes chevauchants.
    let chain = [0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01];
    assert_eq!(find_and_parse_vol(&chain), Err(VolError::NotFound));
    assert_eq!(validate_packet_vols(&base, &chain), Ok(()));
}

#[test]
fn given_different_vol_beyond_64kib_when_validated_then_changed_detected() {
    // Point 2 : validate_packet_vols parcourt tout le paquet (au-dela de MAX_VOL_SCAN_BYTES = 64 Kio).
    let base = find_and_parse_vol(&build_vol(&VolSpec::default())).unwrap();
    let qpel_vol = build_vol(&VolSpec { qpel: true, ..Default::default() });

    let mut pkt = vec![0xAA; MAX_VOL_SCAN_BYTES + 128];
    pkt.extend_from_slice(&qpel_vol);
    assert_eq!(validate_packet_vols(&base, &pkt), Err(VolError::Changed));
}
#[test]
fn given_b5_verid_2_in_packet_then_same_vol_in_next_packet_when_validated_then_refused() {
    // VOL sans is_object_layer_identifier : lu avec verid=1, valide sans QPel ;
    // lu avec verid=2, le bit suivant active QPel (ou change la structure).
    let vol_verid1_bytes = build_vol(&VolSpec { verid: None, ..Default::default() });
    let expected = find_and_parse_vol(&vol_verid1_bytes).expect("VOL verid=1 valide");
    assert_eq!(expected.verid, 1);
    assert!(!expected.quarter_sample);
    assert_eq!(expected.validate_supported(), Ok(()));

    // B5 annoncant visual_object_verid = 2 (`1 | 0010 | 001 | ...` = 0x91, 0x13).
    let b5_verid2 = [0x00, 0x00, 0x01, 0xB5, 0x91, 0x13];
    // Preuve du risque : meme VOL lu avec B5(verid=2) devant n'est pas le meme flux (verid=2).
    let mut combined = b5_verid2.to_vec();
    combined.extend_from_slice(&vol_verid1_bytes);
    if let Ok(reinterpreted) = find_and_parse_vol(&combined) {
        assert_eq!(reinterpreted.verid, 2);
        assert!(!expected.same_stream_params(&reinterpreted));
    }

    // Paquet 1 contenant B5(verid=2) seul : doit etre refuse immediatement par validate_packet_vols.
    assert_eq!(validate_packet_vols(&expected, &b5_verid2), Err(VolError::Changed));
}

#[test]
fn given_b5_with_different_verid_after_vol_in_codec_private_when_parsed_then_refused() {
    // B5(verid=2) place apres un VOL(verid=1) dans codec_private : refuse des l'ouverture.
    let mut codec_private = build_vol(&VolSpec { verid: None, ..Default::default() });
    codec_private.extend_from_slice(&[0x00, 0x00, 0x01, 0xB5, 0x91, 0x13]); // B5 verid=2
    assert_eq!(find_and_parse_vol(&codec_private), Err(VolError::Changed));
}

#[test]
fn given_repeated_identical_b5_in_packet_when_validated_then_accepted() {
    // 1. Flux verid=1 : B5 sans identifiant (verid=1) repete -> accepte.
    let vol_v1 = find_and_parse_vol(&build_vol(&VolSpec { verid: None, ..Default::default() })).unwrap();
    assert_eq!(vol_v1.visual_object_verid, 1);
    let b5_v1 = [0x00, 0x00, 0x01, 0xB5, 0x09];
    assert_eq!(validate_packet_vols(&vol_v1, &b5_v1), Ok(()));

    // 2. Flux FFmpeg mpeg4 (verid=5 herite de B5) : B5(verid=5) repete et VOL repete sans B5 -> acceptes.
    let b5_v5 = [0x00, 0x00, 0x01, 0xB5, 0xA9, 0x13];
    // VOL valide sans is_object_layer_identifier mais encode avec la syntaxe verid != 1 (sprite 2 bits, qpel, newpred).
    let mut vol_v5_body = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(0x01, 8); // video_object_type_indication
    bw.write_bits(0, 1); // is_object_layer_identifier = 0 (herite verid=5 du B5)
    bw.write_bits(1, 4); // aspect_ratio_info
    bw.write_bits(0, 1); // vol_control_parameters
    bw.write_bits(0, 2); // rectangular
    bw.write_bits(1, 1); // marker
    bw.write_bits(30_000, 16); // vop_time_increment_resolution
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // fixed_vop_rate
    bw.write_bits(1, 1); // marker
    bw.write_bits(512, 13); // width
    bw.write_bits(1, 1); // marker
    bw.write_bits(272, 13); // height
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // interlaced
    bw.write_bits(1, 1); // obmc_disable
    bw.write_bits(0, 2); // sprite_enable (2 bits car verid=5 != 1)
    bw.write_bits(0, 1); // not_8_bit
    bw.write_bits(0, 1); // quant_type
    bw.write_bits(0, 1); // quarter_sample = false (present car verid=5 != 1)
    bw.write_bits(1, 1); // complexity_estimation_disable
    bw.write_bits(1, 1); // resync_marker_disable
    bw.write_bits(0, 1); // data_partitioned
    bw.write_bits(0, 1); // newpred_enable (verid != 1)
    bw.write_bits(0, 1); // reduced_resolution_vop_enable (verid != 1)
    bw.write_bits(0, 1); // scalability
    vol_v5_body.extend_from_slice(&bw.finish());

    let mut codec_private_v5 = b5_v5.to_vec();
    codec_private_v5.extend_from_slice(&vol_v5_body);
    let vol_v5 = find_and_parse_vol(&codec_private_v5).expect("VOL heritant de B5 verid=5");
    assert_eq!((vol_v5.verid, vol_v5.visual_object_verid), (5, 5));
    assert_eq!(vol_v5.validate_supported(), Ok(()));
    assert_eq!(validate_packet_vols(&vol_v5, &b5_v5), Ok(()));
    assert_eq!(validate_packet_vols(&vol_v5, &vol_v5_body), Ok(()));
    assert_eq!(validate_packet_vols(&vol_v5, &codec_private_v5), Ok(()));

    // Un B5(verid=2) ou B5 sans identifiant (verid=1) sur ce flux verid=5 est refuse.
    let b5_v2 = [0x00, 0x00, 0x01, 0xB5, 0x91, 0x13];
    assert_eq!(validate_packet_vols(&vol_v5, &b5_v2), Err(VolError::Changed));
    assert_eq!(validate_packet_vols(&vol_v5, &b5_v1), Err(VolError::Changed));
}

/// Point 3 (regle unique B5) : VOL avec identifiant explicite (verid=2) different du B5 (verid=1),
/// B5 repete a l'identique -> accepte a l'ouverture (`find_and_parse_vol`) comme en lecture
/// (`validate_packet_vols`), et B5 de verid different du dernier verid herite refuse des deux cotes.
#[test]
fn given_vol_with_explicit_verid_different_from_b5_when_b5_repeated_then_consistent_open_and_packet() {
    let b5_v1 = [0x00, 0x00, 0x01, 0xB5, 0x09];
    let b5_v2 = [0x00, 0x00, 0x01, 0xB5, 0x91, 0x13];
    let vol_explicit_v2 = build_vol(&VolSpec { verid: Some(2), ..Default::default() });

    // B5(v1) + VOL(explicite v2) + B5(v1) : meme B5 repete -> accepte partout.
    let mut stream_same_b5 = b5_v1.to_vec();
    stream_same_b5.extend_from_slice(&vol_explicit_v2);
    stream_same_b5.extend_from_slice(&b5_v1);

    let parsed = find_and_parse_vol(&stream_same_b5).expect("B5(v1) repete apres VOL(explicite v2) doit passer");
    assert_eq!((parsed.verid, parsed.visual_object_verid), (2, 1));
    assert_eq!(validate_packet_vols(&parsed, &stream_same_b5), Ok(()));
    assert_eq!(validate_packet_vols(&parsed, &b5_v1), Ok(()));

    // B5(v1) + VOL(explicite v2) + B5(v2) : B5 change par rapport au verid herite (1) -> refuse partout.
    let mut stream_diff_b5 = b5_v1.to_vec();
    stream_diff_b5.extend_from_slice(&vol_explicit_v2);
    stream_diff_b5.extend_from_slice(&b5_v2);
    assert_eq!(find_and_parse_vol(&stream_diff_b5), Err(VolError::Changed));
    assert_eq!(validate_packet_vols(&parsed, &b5_v2), Err(VolError::Changed));
}
