//! Sonde HEVC : profondeur de bits et chrominance lus dans l'en-tête `hvcC` (MKV, MP4, MOV). Fichiers fictifs
//! fabriqués par du code (ZZ-TEST-*), aucun média réel.

use std::io::Cursor;
use std::process::Command;

use utsushi_analyze::corpus::*;
use utsushi_analyze::corpus_mkv::{build_reference_mkv, hvcc_synthetic};
use utsushi_analyze::corpus_mov::{SynthMovSpec, build_synth_mov};
use utsushi_analyze::{DemuxError, MovDemuxer, ProbeError, probe};
use utsushi_ipc::{ErrorCode, PixelFormat};

fn mkv(hvcc: &[u8]) -> Vec<u8> {
    build_reference_mkv("V_MPEGH/ISO/HEVC", hvcc, None, &[], None)
}

fn mp4_or_mov(brand: &[u8; 4], hvcc: &[u8]) -> Vec<u8> {
    let stsd = stsd_video_with(b"hvc1", 1916, 1080, &[&boxed(b"hvcC", hvcc)]);
    let trak = trak_described(None, &mdhd_language(None), &hdlr(b"vide"), Some(&stsd));
    let mvhd = mvhd_v0(1000, 60_000);
    let ftyp = boxed(b"ftyp", &[brand.as_slice(), &[0; 4], brand.as_slice()].concat());
    concat(&[&ftyp, &container(b"moov", &[&mvhd, &trak])])
}

fn pixel_format(bytes: Vec<u8>) -> Result<PixelFormat, ProbeError> {
    probe(Cursor::new(bytes)).map(|info| info.video.expect("vidéo").pixel_format)
}

#[test]
fn given_un_mkv_hevc_main_10_when_on_sonde_then_p010() {
    assert_eq!(pixel_format(mkv(&hvcc_synthetic(1, 2, 2))), Ok(PixelFormat::P010));
}

#[test]
fn given_un_mp4_et_un_mov_hevc_10_bits_when_on_sonde_then_p010() {
    let hvcc = hvcc_synthetic(1, 2, 2);
    for brand in [b"isom", b"qt  "] {
        assert_eq!(pixel_format(mp4_or_mov(brand, &hvcc)), Ok(PixelFormat::P010), "{brand:?}");
    }
}

/// #215 : la sonde ne dit `Unknown` pour un HEVC de profondeur inconnue que sans `hvcC`, et ce fichier ne se lit pas :
/// le principal peut donc prendre `Unknown` pour du 8 bits.
#[test]
fn given_un_mov_hevc_sans_hvcc_when_ouvert_then_profondeur_inconnue_et_demultiplexage_refuse() {
    let mov = build_synth_mov(&SynthMovSpec {
        codec_fourcc: *b"hev1",
        config_fourcc: *b"free",
        config_bytes: hvcc_synthetic(1, 2, 2),
        ..SynthMovSpec::default()
    });
    assert_eq!(pixel_format(mov.clone()), Ok(PixelFormat::Unknown));
    assert!(matches!(MovDemuxer::open(Cursor::new(mov)), Err(DemuxError::MissingCodecPrivate)));
}

#[test]
fn given_un_mkv_hevc_8_bits_420_when_on_sonde_then_non_regression() {
    assert_eq!(pixel_format(mkv(&hvcc_synthetic(1, 0, 0))), Ok(PixelFormat::Unknown));
}

#[test]
fn given_un_mp4_et_un_mov_hevc_8_bits_420_when_on_sonde_then_non_regression() {
    let hvcc = hvcc_synthetic(1, 0, 0);
    for brand in [b"isom", b"qt  "] {
        assert_eq!(pixel_format(mp4_or_mov(brand, &hvcc)), Ok(PixelFormat::Unknown), "{brand:?}");
    }
}

#[test]
fn given_un_hevc_4_2_2_8_bits_when_on_sonde_then_erreur_typee_de_chrominance() {
    let hvcc = hvcc_synthetic(2, 0, 0);
    for bytes in [mkv(&hvcc), mp4_or_mov(b"isom", &hvcc), mp4_or_mov(b"qt  ", &hvcc)] {
        let erreur = pixel_format(bytes).unwrap_err();
        assert_eq!(erreur, ProbeError::UnsupportedChroma);
        assert_eq!(erreur.code(), ErrorCode::UnsupportedChroma);
    }
}

#[test]
fn given_un_hevc_4_2_2_10_bits_ou_4_4_4_when_on_sonde_then_refuse_chrominance_avant_decodeur() {
    for (chroma, luma_m8, chroma_m8) in [(2, 2, 2), (3, 0, 0), (3, 2, 2)] {
        let hvcc = hvcc_synthetic(chroma, luma_m8, chroma_m8);
        for bytes in [mkv(&hvcc), mp4_or_mov(b"isom", &hvcc), mp4_or_mov(b"qt  ", &hvcc)] {
            let erreur = pixel_format(bytes).unwrap_err();
            assert_eq!(erreur, ProbeError::UnsupportedChroma);
            assert_eq!(erreur.code(), ErrorCode::UnsupportedChroma);
        }
    }
}

#[test]
fn given_un_hevc_12_bits_when_on_sonde_then_refuse_profondeur_avant_decodeur() {
    let hvcc = hvcc_synthetic(1, 4, 4);
    for bytes in [mkv(&hvcc), mp4_or_mov(b"isom", &hvcc), mp4_or_mov(b"qt  ", &hvcc)] {
        let erreur = pixel_format(bytes).unwrap_err();
        assert_eq!(erreur, ProbeError::UnsupportedBitDepth);
        assert_eq!(erreur.code(), ErrorCode::UnsupportedBitDepth);
    }
}

#[test]
fn given_un_hvcc_tronque_when_on_sonde_then_corrompu_sans_panique() {
    let bon = hvcc_synthetic(1, 2, 2);
    for cut in 0..bon.len() {
        for bytes in [mkv(&bon[..cut]), mp4_or_mov(b"isom", &bon[..cut])] {
            let erreur = probe(Cursor::new(bytes)).expect_err("hvcC tronqué");
            assert_eq!(erreur.code(), ErrorCode::CorruptMedia, "{erreur:?}");
        }
    }
}

/// Essai local sur un MKV HEVC Main 10 de largeur 1916 (non multiple de 8) et AAC 5.1 généré par ffmpeg.
#[test]
#[ignore = "ffmpeg et libx265 requis ; essai local de non-régression"]
fn given_un_mkv_hevc_main10_1916x1080_ffmpeg_when_on_sonde_then_p010() {
    let path = std::env::temp_dir().join(format!("ZZ-TEST-hevc-main10-1916-{}.mkv", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1916x1080:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "2",
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=error",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-ac",
            "6",
            "-channel_layout",
            "5.1",
            "-ar",
            "48000",
            "-f",
            "matroska",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg requis pour générer le MKV HEVC Main 10 fictif");
    assert!(status.success(), "échec génération MKV HEVC Main 10 fictif");
    let bytes = std::fs::read(&path).expect("lecture du MKV fictif");
    let _ = std::fs::remove_file(&path);
    assert_eq!(pixel_format(bytes), Ok(PixelFormat::P010));
}
