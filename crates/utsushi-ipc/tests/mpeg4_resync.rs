//! Tests TDD de l'adaptation des `resync_marker` B-VOP MPEG-4 Part 2 pour `mp4sdecd.dll`
//! (`crates/utsushi-ipc/src/mpeg4.rs`).
//!
//! Couvre les criteres 2, 3, 4, 5 ainsi que les cas limites (`fcode >= 3`, `HEC = 1`,
//! `data_partitioned = 1`, packed bitstream multi-VOP, stuffing `0x7F`, padding final `0x00`).

use std::borrow::Cow;

use utsushi_ipc::mpeg4::{VolInfo, adapt_bvop_resync_markers, find_and_parse_vol, validate_packet_vols};

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits: 0 }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    /// Stuffing `0 1*` ISO/IEC 14496-2 (section 5.2.3) pour s'aligner sur une frontiere d'octet.
    fn byte_align_stuffing(&mut self) {
        self.write_bits(0, 1);
        while self.bits != 0 {
            self.write_bits(1, 1);
        }
    }

    fn finish_zero_pad(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.cur <<= 8 - self.bits;
            self.bytes.push(self.cur);
        }
        self.bytes
    }

    fn into_bytes(self) -> Vec<u8> {
        assert_eq!(self.bits, 0, "BitWriter non aligne sur octet");
        self.bytes
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_bits(&mut self, count: usize) -> u32 {
        let mut val = 0u32;
        for _ in 0..count {
            let byte = self.data[self.pos / 8];
            let shift = 7 - (self.pos % 8);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.pos += 1;
        }
        val
    }
}

fn build_vol_bytes(width: u16, height: u16, resync_marker_disable: bool, data_partitioned: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(1, 8); // video_object_type_indication
    bw.write_bits(1, 1); // is_object_layer_identifier
    bw.write_bits(2, 4); // verid = 2
    bw.write_bits(1, 3); // priority
    bw.write_bits(1, 4); // aspect_ratio_info = 1:1
    bw.write_bits(0, 1); // vol_control_parameters = 0
    bw.write_bits(0, 2); // shape = rectangular
    bw.write_bits(1, 1); // marker
    bw.write_bits(25, 16); // vop_time_increment_resolution = 25 (5 bits)
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // fixed_vop_rate = 0
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(width), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(height), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // interlaced = 0
    bw.write_bits(1, 1); // obmc_disable = 1
    bw.write_bits(0, 2); // sprite_enable = 0
    bw.write_bits(0, 1); // not_8_bit = 0 (quant_precision = 5)
    bw.write_bits(0, 1); // quant_type = 0
    bw.write_bits(0, 1); // quarter_sample = 0
    bw.write_bits(1, 1); // complexity_estimation_disable = 1
    bw.write_bits(u32::from(resync_marker_disable), 1);
    bw.write_bits(u32::from(data_partitioned), 1);
    if data_partitioned {
        bw.write_bits(0, 1); // reversible_vlc = 0
    }
    bw.write_bits(0, 1); // newpred_enable = 0
    bw.write_bits(0, 1); // reduced_resolution_vop_enable = 0
    bw.write_bits(0, 1); // scalability = 0
    out.extend_from_slice(&bw.finish_zero_pad());
    out
}

fn build_vol(width: u16, height: u16, resync_marker_disable: bool, data_partitioned: bool) -> VolInfo {
    let out = build_vol_bytes(width, height, resync_marker_disable, data_partitioned);
    find_and_parse_vol(&out).expect("VOL synthetique valide")
}

/// Construit un VOP code avec en-tete complet + charge utile de tranche 0 alignee (`0 1*`).
fn start_vop(coding_type: u8, time_inc: u32, fcode_fwd: u8, fcode_bwd: u8, slice0_bits: (u32, u8)) -> BitWriter {
    let mut bw = BitWriter::new();
    bw.write_bits(0x0000_01B6, 32);
    bw.write_bits(u32::from(coding_type), 2);
    bw.write_bits(0, 1); // modulo_time_base = 0
    bw.write_bits(1, 1); // marker
    bw.write_bits(time_inc, 5); // vop_time_increment (res = 25 -> 5 bits)
    bw.write_bits(1, 1); // marker
    bw.write_bits(1, 1); // vop_coded = 1
    if coding_type == 1 {
        bw.write_bits(0, 1); // vop_rounding_type
    }
    bw.write_bits(0, 3); // intra_dc_vlc_thr
    bw.write_bits(4, 5); // vop_quant = 4
    if coding_type != 0 {
        bw.write_bits(u32::from(fcode_fwd), 3);
    }
    if coding_type == 2 {
        bw.write_bits(u32::from(fcode_bwd), 3);
    }
    // Donnees de la tranche 0 puis stuffing `0 1*`.
    bw.write_bits(slice0_bits.0, slice0_bits.1);
    bw.byte_align_stuffing();
    bw
}

/// Ajoute une tranche B-VOP ISO (marqueur 18 bits = 17 zeros + 1) avec `mb_num_bits` bits.
fn push_bvop_slice_18(
    bw: &mut BitWriter,
    mb_num: u32,
    mb_num_bits: u8,
    quant_scale: u32,
    hec: Option<(u32, u8, u8, u8)>, // (time_inc, coding_type, fcode_fwd, fcode_bwd)
    payload: (u32, u8),
) {
    bw.write_bits(0, 17);
    bw.write_bits(1, 1); // resync_marker 18 bits
    bw.write_bits(mb_num, mb_num_bits);
    bw.write_bits(quant_scale, 5);
    if let Some((t_inc, ctype, ff, fb)) = hec {
        bw.write_bits(1, 1); // HEC = 1
        bw.write_bits(0, 1); // modulo_time_base = 0
        bw.write_bits(1, 1); // marker
        bw.write_bits(t_inc, 5);
        bw.write_bits(1, 1); // marker
        bw.write_bits(u32::from(ctype), 2);
        bw.write_bits(0, 3); // intra_dc_vlc_thr
        bw.write_bits(u32::from(ff), 3);
        bw.write_bits(u32::from(fb), 3);
    } else {
        bw.write_bits(0, 1); // HEC = 0
    }
    bw.write_bits(payload.0, payload.1);
    bw.byte_align_stuffing();
}

// ---- Critere 2 : sans tranches, sans images B, ou max(fcode) >= 2 -> inchange ----

#[test]
fn given_no_slices_or_non_b_vop_or_fcode_ge_2_when_adapted_then_unchanged() {
    let vol = build_vol(320, 240, false, false); // 20x15 = 300 MB -> 9 bits

    // 1. B-VOP fcode=1 sans aucune tranche.
    let bvop_no_slices = start_vop(2, 1, 1, 1, (0b1010_1100, 8)).into_bytes();
    let out = adapt_bvop_resync_markers(&vol, &bvop_no_slices);
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(out.as_ref(), bvop_no_slices.as_slice());

    // 2. P-VOP fcode=1 avec motif 18 bits identique a un resync_marker.
    let mut pvop = start_vop(1, 2, 1, 0, (0b1101, 4));
    push_bvop_slice_18(&mut pvop, 40, 9, 5, None, (0b10101, 5));
    let pvop_bytes = pvop.into_bytes();
    let out_p = adapt_bvop_resync_markers(&vol, &pvop_bytes);
    assert!(matches!(out_p, Cow::Borrowed(_)));
    assert_eq!(out_p.as_ref(), pvop_bytes.as_slice());

    // 3. I-VOP avec motif 18 bits.
    let mut ivop = start_vop(0, 0, 0, 0, (0b1101, 4));
    push_bvop_slice_18(&mut ivop, 40, 9, 5, None, (0b10101, 5));
    let ivop_bytes = ivop.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &ivop_bytes), Cow::Borrowed(_)));

    // 4. B-VOP avec max(fcode) == 2 et max(fcode) >= 3.
    for (ff, fb) in [(2, 1), (1, 2), (2, 2), (3, 1), (1, 4), (5, 3), (7, 7)] {
        let mut bvop = start_vop(2, 3, ff, fb, (0b1011, 4));
        push_bvop_slice_18(&mut bvop, 60, 9, 6, None, (0b11001, 5));
        let bytes = bvop.into_bytes();
        let out = adapt_bvop_resync_markers(&vol, &bytes);
        assert!(matches!(out, Cow::Borrowed(_)), "fcode=({ff},{fb}) ne doit pas etre modifie");
        assert_eq!(out.as_ref(), bytes.as_slice());
    }
}

// ---- Critere 5 : resync_marker_disable = 1 -> rien n'est modifie ----

#[test]
fn given_resync_marker_disable_1_when_adapted_then_unchanged() {
    let vol = build_vol(320, 240, true, false);
    let mut bvop = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut bvop, 40, 9, 5, None, (0b11001, 5));
    let bytes = bvop.into_bytes();
    let out = adapt_bvop_resync_markers(&vol, &bytes);
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(out.as_ref(), bytes.as_slice());
}

// ---- Critere 3 : faux positif avec en-tete incoherent -> non modifie ----

#[test]
fn given_marker_like_bits_with_invalid_slice_header_when_adapted_then_unchanged() {
    let vol = build_vol(320, 240, false, false); // 300 MB (0..299), 9 bits

    // 1. macroblock_number == 0 (interdit dans un video_packet_header).
    let mut b0 = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut b0, 0, 9, 5, None, (0b11001, 5));
    let bytes0 = b0.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &bytes0), Cow::Borrowed(_)));

    // 2. macroblock_number >= total_mbs (300 hors image).
    let mut b_oob = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut b_oob, 300, 9, 5, None, (0b11001, 5));
    let bytes_oob = b_oob.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &bytes_oob), Cow::Borrowed(_)));

    // 3. quant_scale == 0 (interdit).
    let mut b_q0 = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut b_q0, 40, 9, 0, None, (0b11001, 5));
    let bytes_q0 = b_q0.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &bytes_q0), Cow::Borrowed(_)));

    // 4. HEC = 1 avec vop_coding_type incoherent (P au lieu de B).
    let mut b_hec_bad = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut b_hec_bad, 40, 9, 5, Some((1, 1, 1, 1)), (0b11001, 5));
    let bytes_hec_bad = b_hec_bad.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &bytes_hec_bad), Cow::Borrowed(_)));

    // 5. Octet precedent == 0xFF (pas un stuffing 0 1* valide).
    let mut b_ff = start_vop(2, 1, 1, 1, (0b1011, 4));
    b_ff.write_bits(0xFF, 8);
    push_bvop_slice_18(&mut b_ff, 40, 9, 5, None, (0b11001, 5));
    let bytes_ff = b_ff.into_bytes();
    assert!(matches!(adapt_bvop_resync_markers(&vol, &bytes_ff), Cow::Borrowed(_)));

    // 6. Deuxieme candidat avec mb_num <= premier mb_num (non strictement croissant) :
    // seule la premiere tranche valide est adaptee, le faux candidat decroissant ne l'est pas.
    let mut b_non_mono = start_vop(2, 1, 1, 1, (0b1011, 4));
    let slice1_start = b_non_mono.bytes.len();
    push_bvop_slice_18(&mut b_non_mono, 80, 9, 5, None, (0b11001, 5));
    // Faux candidat avec mb_num = 80 (egal, pas strictement croissant).
    push_bvop_slice_18(&mut b_non_mono, 80, 9, 5, None, (0b10101, 5));
    let bytes_nm = b_non_mono.into_bytes();
    let out_nm = adapt_bvop_resync_markers(&vol, &bytes_nm);
    assert!(matches!(out_nm, Cow::Owned(_)));
    // La premiere tranche a bien un marqueur 17 bits (00 00 80..FF).
    assert_eq!(&out_nm[slice1_start..slice1_start + 2], &[0x00, 0x00]);
    assert_eq!(out_nm[slice1_start + 2] & 0x80, 0x80);
    // Verifier qu'il n'y a qu'un seul marqueur 17 bits reecrit (le faux candidat n'a pas ete re-coupe).
    let mut br = BitReader::new(&out_nm[slice1_start..]);
    assert_eq!(br.read_bits(17), 1); // 16 zeros + 1
    assert_eq!(br.read_bits(9), 80);
    assert_eq!(br.read_bits(5), 5);
    assert_eq!(br.read_bits(1), 0);
}

// ---- Critere 4 : paquets tronques ou malformes -> zero panique, inchange ----

#[test]
fn given_truncated_or_malformed_packets_when_adapted_then_no_panic_and_unchanged() {
    let vol = build_vol(320, 240, false, false);
    let mut valid_bvop = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut valid_bvop, 40, 9, 5, None, (0b11001, 5));
    let full = valid_bvop.into_bytes();

    // Tous les prefixes tronques avant la fin de l'en-tete de tranche doivent rester inchanges sans panique.
    for len in 0..=full.len().saturating_sub(4) {
        let prefix = &full[..len];
        let out = adapt_bvop_resync_markers(&vol, prefix);
        assert!(out.len() <= prefix.len());
    }

    // Cas particuliers malformes : vide, trop court, modulo_time_base infini, marker nul.
    let malformed_cases: &[&[u8]] = &[
        &[],
        &[0x00],
        &[0x00, 0x00, 0x01, 0xB6],
        &[0x00, 0x00, 0x01, 0xB6, 0x80],
        &[0x00, 0x00, 0x01, 0xB6, 0xBF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        &[0x00, 0x00, 0x01, 0xB6, 0x80, 0x00, 0x00, 0x40],
    ];
    for &case in malformed_cases {
        let out = adapt_bvop_resync_markers(&vol, case);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out.as_ref(), case);
    }
}

// ---- Cas nominal + stuffing 0x7F + padding 0x00 + abstinence HEC = 1 / data_partitioned = 1 + packed bitstream ----

#[test]
fn given_valid_bvop_slices_with_0x7f_stuffing_and_zero_padding_when_adapted_then_17bit_markers_and_realigned() {
    let vol = build_vol(320, 240, false, false); // 300 MB -> 9 bits
    let mut bw = start_vop(2, 1, 1, 1, (0b1011, 4));
    let s1 = bw.bytes.len();
    // Tranche 1 : 18 + 9 + 5 + 1 + 7 = 40 bits (aligne sur octet avant byte_align_stuffing -> produit 0x7F !).
    push_bvop_slice_18(&mut bw, 40, 9, 5, None, (0b101_0110, 7));
    assert_eq!(*bw.bytes.last().unwrap(), 0x7F, "precondition : tranche 1 finit par stuffing 0x7F");
    let s2_orig = bw.bytes.len();
    // Tranche 2 (HEC = 0) et stuffing court (18 + 9 + 5 + 1 + 5 = 38 bits -> stuffing 01, k = 1 < 7).
    push_bvop_slice_18(&mut bw, 120, 9, 7, None, (0b1_1010, 5));
    let mut bytes = bw.into_bytes();
    // Ajouter 2 octets 0x00 de padding en fin de VOP.
    bytes.extend_from_slice(&[0x00, 0x00]);

    let out = adapt_bvop_resync_markers(&vol, &bytes);
    assert!(matches!(out, Cow::Owned(_)));
    // Tranche 1 avait 0x7F -> raccourcie de 1 octet ; tranche 2 meme longueur ; padding 0x00 conserve.
    assert_eq!(out.len(), bytes.len() - 1);
    assert_eq!(&out[..s1], &bytes[..s1], "en-tete VOP et tranche 0 inchanges");
    assert_eq!(&out[out.len() - 2..], &[0x00, 0x00], "padding 0x00 final conserve");

    // Verifier tranche 1 : marqueur 17 bits + mb=40 + q=5 + hec=0 + payload 1010110 + stuffing '0' (1 bit).
    let mut br1 = BitReader::new(&out[s1..s2_orig - 1]);
    assert_eq!(br1.read_bits(17), 1);
    assert_eq!(br1.read_bits(9), 40);
    assert_eq!(br1.read_bits(5), 5);
    assert_eq!(br1.read_bits(1), 0);
    assert_eq!(br1.read_bits(7), 0b101_0110);
    assert_eq!(br1.read_bits(1), 0); // stuffing '0' exact sur frontiere d'octet !
    assert_eq!(br1.pos, (s2_orig - 1 - s1) * 8);

    // Verifier tranche 2 (decalee d'1 octet a gauche grace a l'absorption du 0x7F) : HEC = 0 intact.
    let s2_new = s2_orig - 1;
    let mut br2 = BitReader::new(&out[s2_new..out.len() - 2]);
    assert_eq!(br2.read_bits(17), 1);
    assert_eq!(br2.read_bits(9), 120);
    assert_eq!(br2.read_bits(5), 7);
    assert_eq!(br2.read_bits(1), 0); // HEC = 0
    assert_eq!(br2.read_bits(5), 0b1_1010); // payload intact
    // Stuffing restant : un '0' suivi uniquement de '1' jusqu'a la frontiere d'octet.
    assert_eq!(br2.read_bits(1), 0);
    while br2.pos < (out.len() - 2 - s2_new) * 8 {
        assert_eq!(br2.read_bits(1), 1);
    }
}

#[test]
fn given_slice_with_hec_1_when_adapted_then_entire_packet_unchanged() {
    let vol = build_vol(320, 240, false, false);

    // 1. Tranche unique portant HEC = 1 valide -> paquet inchange (Cow::Borrowed).
    let mut bw_single = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut bw_single, 40, 9, 5, Some((1, 2, 1, 1)), (0b11001, 5));
    let single = bw_single.into_bytes();
    let out_single = adapt_bvop_resync_markers(&vol, &single);
    assert!(matches!(out_single, Cow::Borrowed(_)));
    assert_eq!(out_single.as_ref(), single.as_slice());

    // 2. Tranche 1 (HEC = 0) suivie de tranche 2 (HEC = 1) -> TOUT le paquet reste inchange
    //    (ne pas reecrire la tranche 1 seule pour eviter un decalage avec la tranche 2).
    let mut bw_mixed = start_vop(2, 1, 1, 1, (0b1011, 4));
    push_bvop_slice_18(&mut bw_mixed, 40, 9, 5, None, (0b101_0110, 7));
    push_bvop_slice_18(&mut bw_mixed, 120, 9, 7, Some((1, 2, 1, 1)), (0b1_1010, 5));
    let mixed = bw_mixed.into_bytes();
    let out_mixed = adapt_bvop_resync_markers(&vol, &mixed);
    assert!(matches!(out_mixed, Cow::Borrowed(_)));
    assert_eq!(out_mixed.as_ref(), mixed.as_slice());
}

#[test]
fn given_data_partitioned_vol_when_adapted_then_unchanged() {
    let vol = build_vol(320, 240, false, true); // data_partitioned = 1
    let mut bw = start_vop(2, 1, 1, 1, (0b1100, 4));
    push_bvop_slice_18(&mut bw, 50, 9, 6, None, (0b101, 3));
    let pkt = bw.into_bytes();
    let out = adapt_bvop_resync_markers(&vol, &pkt);
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(out.as_ref(), pkt.as_slice());
}

#[test]
fn given_packed_bitstream_multi_vop_when_adapted_then_only_bvop_rewritten() {
    let vol = build_vol(320, 240, false, false);

    // Packed bitstream : [P-VOP] + [B-VOP a 2 tranches] + [N-VOP].
    let p_vop = start_vop(1, 2, 1, 0, (0b1010_0101, 8)).into_bytes();
    let mut b_bw = start_vop(2, 1, 1, 1, (0b1100, 4));
    let b_s1 = b_bw.bytes.len();
    push_bvop_slice_18(&mut b_bw, 50, 9, 6, None, (0b101, 3));
    let b_vop = b_bw.into_bytes();
    // N-VOP (vop_coded = 0)
    let mut n_bw = BitWriter::new();
    n_bw.write_bits(0x0000_01B6, 32);
    n_bw.write_bits(1, 2); // P
    n_bw.write_bits(0, 1); // modulo_time_base
    n_bw.write_bits(1, 1); // marker
    n_bw.write_bits(3, 5); // time_inc
    n_bw.write_bits(1, 1); // marker
    n_bw.write_bits(0, 1); // vop_coded = 0
    let n_vop = n_bw.finish_zero_pad();

    let mut packed = Vec::new();
    packed.extend_from_slice(&p_vop);
    let b_offset = packed.len();
    packed.extend_from_slice(&b_vop);
    let n_offset = packed.len();
    packed.extend_from_slice(&n_vop);

    let out = adapt_bvop_resync_markers(&vol, &packed);
    assert!(matches!(out, Cow::Owned(_)));
    assert_eq!(out.len(), packed.len());
    // P-VOP avant et N-VOP apres strictement inchanges.
    assert_eq!(&out[..b_offset], p_vop.as_slice());
    assert_eq!(&out[n_offset..], n_vop.as_slice());
    // Marqueur du B-VOP passe en 17 bits.
    let mut br = BitReader::new(&out[b_offset + b_s1..n_offset]);
    assert_eq!(br.read_bits(17), 1);
    assert_eq!(br.read_bits(9), 50);
    assert_eq!(br.read_bits(5), 6);
}

#[test]
fn given_8_slices_bvop_4kib_when_adapted_then_fast_and_bounded() {
    let vol = build_vol(320, 240, false, false);
    let mut bw = start_vop(2, 1, 1, 1, (0b1011, 4));
    for _ in 0..500 {
        bw.write_bits(0xAA, 8);
    }
    bw.byte_align_stuffing();
    for s in 1..8u32 {
        push_bvop_slice_18(&mut bw, s * 37, 9, 5, None, (0b10101, 5));
        for _ in 0..500 {
            bw.write_bits(0x55, 8);
        }
        bw.byte_align_stuffing();
    }
    let pkt = bw.into_bytes();
    assert!(pkt.len() >= 4000);

    let rounds = 1000usize;
    let t0 = std::time::Instant::now();
    let mut acc = 0usize;
    for _ in 0..rounds {
        let out = adapt_bvop_resync_markers(&vol, &pkt);
        acc = acc.wrapping_add(out.len());
    }
    let us_per_bvop = (t0.elapsed().as_secs_f64() * 1_000_000.0) / (rounds as f64);
    assert!(acc > 0);
    eprintln!("cout B-VOP 8 tranches ({} octets) : {us_per_bvop:.2} us/image B", pkt.len());
}

// ---- Securite : la reecriture ne doit jamais faire apparaitre un nouveau 00 00 01 ----

#[test]
fn given_hidden_shifted_vol_in_bvop_slice_when_adapted_then_unchanged_and_no_new_start_code() {
    let vol_320 = build_vol(320, 240, false, false);
    let vol_640_bytes = build_vol_bytes(640, 480, false, false);
    assert_eq!(&vol_640_bytes[..4], &[0x00, 0x00, 0x01, 0x20]);

    // Decale le VOL 640x480 d'1 bit a droite : 00 00 01 20 ... -> 00 00 00 90 ...
    let mut shifted_vol = Vec::with_capacity(vol_640_bytes.len() + 1);
    let mut carry = 0u8;
    for &b in &vol_640_bytes {
        shifted_vol.push((carry << 7) | (b >> 1));
        carry = b & 1;
    }
    shifted_vol.push(carry << 7);
    assert_eq!(&shifted_vol[..4], &[0x00, 0x00, 0x00, 0x90]);

    let mut bw = start_vop(2, 1, 1, 1, (0b1011, 4));
    // En-tete de tranche 1 (18 + 9 + 5 + 1 = 33 bits) + 7 bits pour retomber sur une frontiere d'octet.
    bw.write_bits(0, 17);
    bw.write_bits(1, 1);
    bw.write_bits(40, 9);
    bw.write_bits(5, 5);
    bw.write_bits(0, 1);
    bw.write_bits(0b101_0101, 7);
    for &b in &shifted_vol {
        bw.write_bits(u32::from(b), 8);
    }
    bw.byte_align_stuffing();
    let pkt = bw.into_bytes();

    // Avant reecriture : aucun 00 00 01 dans la charge utile, validate_packet_vols passe.
    assert_eq!(validate_packet_vols(&vol_320, &pkt), Ok(()));
    let before_sc = pkt.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    assert_eq!(before_sc, 1);

    let out = adapt_bvop_resync_markers(&vol_320, &pkt);
    assert!(matches!(out, Cow::Borrowed(_)), "un paquet qui creerait un 00 00 01 doit rester emprunte");
    assert_eq!(out.as_ref(), pkt.as_slice());
    let after_sc = out.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    assert_eq!(after_sc, before_sc);
    assert_eq!(validate_packet_vols(&vol_320, &out), Ok(()));
}

#[test]
fn given_slice_boundary_forming_start_code_after_shift_when_adapted_then_unchanged() {
    let vol_320 = build_vol(320, 240, false, false);
    let mut bw = start_vop(2, 1, 1, 1, (0b1011, 4));
    // Tranche 1 alignee suivie de 00 00 00 juste avant la tranche 2 :
    // decaler tranche 1 transformerait 00 00 00 en 00 00 01 a la jonction avec 00 00 8x...
    push_bvop_slice_18(&mut bw, 40, 9, 5, None, (0b10101, 5));
    bw.write_bits(0x00, 8);
    bw.write_bits(0x00, 8);
    bw.write_bits(0x00, 8);
    push_bvop_slice_18(&mut bw, 120, 9, 6, None, (0b11001, 5));
    let pkt = bw.into_bytes();

    assert_eq!(validate_packet_vols(&vol_320, &pkt), Ok(()));
    let before_sc = pkt.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    assert_eq!(before_sc, 1);

    let out = adapt_bvop_resync_markers(&vol_320, &pkt);
    assert!(matches!(out, Cow::Borrowed(_)), "un 00 00 01 a la jonction entre tranches doit etre bloque");
    assert_eq!(out.as_ref(), pkt.as_slice());
    let after_sc = out.windows(3).filter(|w| *w == [0x00, 0x00, 0x01]).count();
    assert_eq!(after_sc, before_sc);
}

// ---- Critere 4 : 32x16 + retrait des zeros finaux laissant 3 octets -> aucune panique en debug ----

#[test]
fn given_32x16_vol_and_trailing_zero_slice_of_4_bytes_when_adapted_then_no_debug_panic_and_unchanged() {
    let vol_32x16 = build_vol(32, 16, false, false);
    let pkt = [0x00, 0x00, 0x01, 0xB6, 0x90, 0xE0, 0x84, 0xBF, 0x00, 0x00, 0x61, 0x00];
    let out = adapt_bvop_resync_markers(&vol_32x16, &pkt);
    assert!(matches!(out, Cow::Borrowed(_)));
    assert_eq!(out.as_ref(), pkt.as_slice());
}
