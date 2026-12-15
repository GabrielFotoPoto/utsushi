//! Sonde H.264 : profondeur de bits et chrominance lues dans le SPS (MKV, MP4, MOV). Fichiers fictifs fabriqués par
//! du code (ZZ-TEST-*), aucun média réel.

use std::io::Cursor;

use utsushi_analyze::corpus::*;
use utsushi_analyze::corpus_mkv::{avcc_high_8_bit, avcc_synthetic, avcc_two_sps, build_reference_mkv};
use utsushi_analyze::{ProbeError, probe};
use utsushi_ipc::{ErrorCode, PixelFormat};

fn mkv(avcc: &[u8]) -> Vec<u8> {
    build_reference_mkv("V_MPEG4/ISO/AVC", avcc, None, &[], None)
}

fn mp4_or_mov(brand: &[u8; 4], avcc: &[u8]) -> Vec<u8> {
    let stsd = stsd_video_with(b"avc1", 640, 480, &[&boxed(b"avcC", avcc)]);
    let trak = trak_described(None, &mdhd_language(None), &hdlr(b"vide"), Some(&stsd));
    let mvhd = mvhd_v0(1000, 60_000);
    let ftyp = boxed(b"ftyp", &[brand.as_slice(), &[0; 4], brand.as_slice()].concat());
    concat(&[&ftyp, &container(b"moov", &[&mvhd, &trak])])
}

fn pixel_format(bytes: Vec<u8>) -> Result<PixelFormat, ProbeError> {
    probe(Cursor::new(bytes)).map(|info| info.video.expect("vidéo").pixel_format)
}

#[test]
fn given_un_mkv_h264_high_10_bits_when_on_sonde_then_p010() {
    assert_eq!(pixel_format(mkv(&avcc_synthetic(110, 1, 2, 2))), Ok(PixelFormat::P010));
}

#[test]
fn given_un_mp4_et_un_mov_h264_10_bits_when_on_sonde_then_p010() {
    for brand in [b"isom", b"qt  "] {
        assert_eq!(pixel_format(mp4_or_mov(brand, &avcc_synthetic(110, 1, 2, 2))), Ok(PixelFormat::P010), "{brand:?}");
    }
}

#[test]
fn given_un_high_10_qui_contient_du_8_bits_when_on_sonde_then_il_n_est_pas_refuse() {
    assert_eq!(pixel_format(mkv(&avcc_synthetic(110, 1, 0, 0))), Ok(PixelFormat::Unknown));
    assert_eq!(pixel_format(mp4_or_mov(b"isom", &avcc_synthetic(110, 1, 0, 0))), Ok(PixelFormat::Unknown));
}

#[test]
fn given_un_h264_high_8_bits_4_2_0_when_on_sonde_then_non_regression() {
    assert_eq!(pixel_format(mkv(&avcc_high_8_bit())), Ok(PixelFormat::Unknown));
    assert_eq!(pixel_format(mp4_or_mov(b"qt  ", &avcc_high_8_bit())), Ok(PixelFormat::Unknown));
}

#[test]
fn given_un_h264_4_2_2_8_bits_when_on_sonde_then_erreur_typee_de_chrominance() {
    let avcc = avcc_synthetic(122, 2, 0, 0);
    for bytes in [mkv(&avcc), mp4_or_mov(b"isom", &avcc), mp4_or_mov(b"qt  ", &avcc)] {
        let erreur = pixel_format(bytes).unwrap_err();
        assert_eq!(erreur, ProbeError::UnsupportedChroma);
        assert_eq!(erreur.code(), ErrorCode::UnsupportedChroma);
    }
}

#[test]
fn given_un_h264_4_2_2_10_bits_when_on_sonde_then_refuse_comme_10_bits() {
    assert_eq!(pixel_format(mkv(&avcc_synthetic(122, 2, 2, 2))), Ok(PixelFormat::P010));
}

#[test]
fn given_un_avcc_tronque_ou_un_sps_illisible_when_on_sonde_then_corrompu_sans_panique() {
    let bon = avcc_synthetic(110, 1, 2, 2);
    // SPS annoncé plus long que le bloc, puis bloc tronqué à chaque longueur.
    let mut sps_trop_long = bon.clone();
    sps_trop_long[6] = 0xFF;
    let mut incoherents = vec![sps_trop_long, vec![0x01, 0x6E, 0x00], vec![0x02; 20]];
    // SPS High dont le Exp-Golomb n'a aucun bit à 1.
    incoherents.push([&bon[..8], &[0x67, 0x6E, 0x00, 0x28, 0, 0, 0, 0, 0, 0]].concat());
    for avcc in incoherents {
        for bytes in [mkv(&avcc), mp4_or_mov(b"isom", &avcc)] {
            match probe(Cursor::new(bytes)) {
                Ok(_) => {}
                Err(erreur) => assert_eq!(erreur.code(), ErrorCode::CorruptMedia, "{erreur:?}"),
            }
        }
    }
    for cut in 0..bon.len() {
        let _ = probe(Cursor::new(mkv(&bon[..cut])));
        let _ = probe(Cursor::new(mp4_or_mov(b"isom", &bon[..cut])));
    }
    assert_eq!(pixel_format(mp4_or_mov(b"isom", &[0x02; 20])).unwrap_err().code(), ErrorCode::CorruptMedia);
}

/// Tous les SPS sont transmis au décodeur : un second SPS en 10 bits ou en 4:2:2 est vu par la sonde.
#[test]
fn given_un_second_sps_en_10_bits_ou_en_4_2_2_when_on_sonde_then_il_est_controle() {
    let second_10_bits = avcc_two_sps((100, 1, 0, 0), (110, 1, 2, 2));
    assert_eq!(pixel_format(mkv(&second_10_bits)), Ok(PixelFormat::P010));
    assert_eq!(pixel_format(mp4_or_mov(b"isom", &second_10_bits)), Ok(PixelFormat::P010));
    let second_422 = avcc_two_sps((100, 1, 0, 0), (122, 2, 0, 0));
    assert_eq!(pixel_format(mkv(&second_422)), Err(ProbeError::UnsupportedChroma));
    assert_eq!(pixel_format(mp4_or_mov(b"qt  ", &second_422)), Err(ProbeError::UnsupportedChroma));
    // Non-régression : deux SPS en 8 bits 4:2:0.
    assert_eq!(pixel_format(mkv(&avcc_two_sps((100, 1, 0, 0), (110, 1, 0, 0)))), Ok(PixelFormat::Unknown));
}

/// `avcC` à deux SPS dont le premier est rempli (octets de fin, ignorés) pour que le second SPS commence à
/// `second_start` octets du début du bloc.
fn avcc_second_sps_starting_at(second_start: usize, second: (u8, u32, u32, u32)) -> Vec<u8> {
    let base = avcc_two_sps((100, 1, 0, 0), second);
    let first_len = usize::from(u16::from_be_bytes([base[6], base[7]]));
    let second_header = 8 + first_len;
    let padded_len = second_start - 10;
    let mut avcc = base[..6].to_vec();
    avcc.extend_from_slice(&(padded_len as u16).to_be_bytes());
    avcc.extend_from_slice(&base[8..8 + first_len]);
    avcc.resize(8 + padded_len, 0);
    avcc.extend_from_slice(&base[second_header..]);
    avcc
}

/// Limite réelle de lecture de `avcC` pour un MP4 ou un MOV : 4096 octets. Un second SPS qui commence juste avant
/// est contrôlé, un second SPS qui commence à la limite ne l'est pas : erreur de limite qui cite la borne.
#[test]
fn given_un_second_sps_au_seuil_de_4_kio_when_mp4_ou_mov_then_controle_en_dessous_et_limite_citee_au_dela() {
    let dedans = avcc_second_sps_starting_at(4096 - 8, (110, 1, 2, 2));
    assert_eq!(pixel_format(mp4_or_mov(b"isom", &dedans)), Ok(PixelFormat::P010));
    assert_eq!(pixel_format(mp4_or_mov(b"qt  ", &dedans)), Ok(PixelFormat::P010));

    let dehors = avcc_second_sps_starting_at(4096, (110, 1, 2, 2));
    for brand in [b"isom", b"qt  "] {
        let erreur = pixel_format(mp4_or_mov(brand, &dehors)).unwrap_err();
        assert_eq!(erreur, ProbeError::CodecConfigBeyondLimit);
        assert_eq!(erreur.code(), ErrorCode::LimitExceeded);
        assert!(erreur.to_string().contains("4096"), "{erreur}");
    }
}

/// MKV : le bloc `CodecPrivate` est lu en entier sous budget, jamais tronqué à 4 Kio. Un fichier que le décodeur
/// accepte (ou refuse pour son propre motif) n'est pas déclaré abîmé par la sonde.
#[test]
fn given_un_second_sps_au_dela_de_4_kio_when_mkv_then_controle_sans_troncature() {
    let loin_10_bits = avcc_second_sps_starting_at(5000, (110, 1, 2, 2));
    assert_eq!(pixel_format(mkv(&loin_10_bits)), Ok(PixelFormat::P010));
    let loin_422 = avcc_second_sps_starting_at(5000, (122, 2, 0, 0));
    assert_eq!(pixel_format(mkv(&loin_422)), Err(ProbeError::UnsupportedChroma));
    let loin_8_bits = avcc_second_sps_starting_at(5000, (110, 1, 0, 0));
    assert_eq!(pixel_format(mkv(&loin_8_bits)), Ok(PixelFormat::Unknown));
}

/// Règle de priorité commune (sonde et décodeur) : la profondeur de bits de tous les SPS d'abord, puis la chrominance.
#[test]
fn given_un_sps_4_2_2_8_bits_suivi_d_un_sps_10_bits_when_on_sonde_then_la_profondeur_l_emporte() {
    let avcc = avcc_two_sps((122, 2, 0, 0), (110, 1, 2, 2));
    assert_eq!(pixel_format(mkv(&avcc)), Ok(PixelFormat::P010));
    assert_eq!(pixel_format(mp4_or_mov(b"isom", &avcc)), Ok(PixelFormat::P010));
}
