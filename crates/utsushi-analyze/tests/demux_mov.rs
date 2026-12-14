//! Tests TDD du démultiplexeur MOV (sous-lot F.2b : CF2b-1, CF2b-2, CF2b-3).

use std::io::Cursor;

use utsushi_analyze::corpus_mov::{
    MovExpected, edts_multi_segment_mov, edts_rate_change_mov, fragmented_mov_moof, fragmented_mov_mvex, mov_samples,
    reference_mov_h264, reference_mov_hevc, unsupported_codec_mov,
};
use utsushi_analyze::{DemuxError, MovDemuxer};
use utsushi_ipc::{Codec, ErrorCode};

#[test]
fn cf2b_1_given_zz_test_1080p_mov_h264_moov_fin_ctts_edts_when_lu_et_seek_5s_then_paquets_et_pts_valides() {
    let bytes = reference_mov_h264();
    let mut demux = MovDemuxer::open(Cursor::new(bytes)).expect("ouverture ZZ-TEST-1080p.mov H.264");

    let track = demux.track();
    assert_eq!(track.codec, Codec::H264);
    assert_eq!((track.width, track.height), (1920, 1080));
    assert!(!track.codec_private.is_empty());
    assert_eq!(demux.sample_count(), 300);

    let mut count = 0usize;
    let mut prev_dts = i64::MIN;
    let mut pts_list = Vec::with_capacity(300);
    while let Some(pkt) = demux.next_packet().expect("lecture paquet H.264") {
        assert!(pkt.dts_us >= prev_dts, "DTS décroissant");
        prev_dts = pkt.dts_us;
        assert!(!pkt.data.is_empty());
        pts_list.push(pkt.pts_us);
        count += 1;
    }
    assert_eq!(count, 300);

    // Décalage edts simple appliqué : la première image (ctts=+2000, edts media_time=2000) démarre à 0 us.
    assert_eq!(pts_list[0], 0);
    // Après réordonnancement (comme le ferait la MFT), 0 inversion et pas de doublon.
    pts_list.sort_unstable();
    assert!(pts_list.windows(2).all(|w| w[0] <= w[1]));

    // Seek à 5 s : repart de la dernière image clé <= 5 s et atteint une image pts >= 5 s.
    let target_us = 5_000_000i64;
    demux.seek(target_us).expect("seek 5 s");
    let first_after_seek = demux.next_packet().expect("1er paquet après seek").expect("paquet présent");
    assert!(first_after_seek.keyframe, "le seek doit repartir sur une image clé");
    assert!(first_after_seek.discontinuity, "le 1er paquet après seek doit marquer la discontinuité");
    assert!(first_after_seek.pts_us <= target_us, "image clé après la cible");

    let mut reached_target = false;
    while let Some(pkt) = demux.next_packet().expect("lecture après seek") {
        assert!(!pkt.discontinuity);
        if pkt.pts_us >= target_us {
            reached_target = true;
            break;
        }
    }
    assert!(reached_target, "le seek à 5 s doit livrer une image pts >= 5 s");
}

#[test]
fn cf2b_1_given_zz_test_1080p_mov_hevc_ctts_v1_co64_when_lu_et_seek_5s_then_paquets_et_pts_valides() {
    let bytes = reference_mov_hevc();
    let mut demux = MovDemuxer::open(Cursor::new(bytes)).expect("ouverture ZZ-TEST-1080p-hevc.mov");

    assert_eq!(demux.track().codec, Codec::Hevc);
    assert_eq!(demux.sample_count(), 300);

    let mut count = 0usize;
    while let Some(_pkt) = demux.next_packet().expect("lecture paquet HEVC") {
        count += 1;
    }
    assert_eq!(count, 300);

    let target_us = 5_000_000i64;
    demux.seek(target_us).expect("seek 5 s HEVC");
    let first = demux.next_packet().expect("1er paquet HEVC").expect("paquet présent");
    assert!(first.keyframe);
    assert!(first.pts_us <= target_us);
}

#[test]
fn cf2b_2_given_mov_fragmente_ou_edts_complexe_when_ouvert_then_unsupported_format_sans_chemin() {
    for (label, bytes, expected_err) in [
        ("ZZ-TEST-frag.mov (moof)", fragmented_mov_moof(), DemuxError::FragmentedMov),
        ("ZZ-TEST-frag.mov (mvex)", fragmented_mov_mvex(), DemuxError::FragmentedMov),
        ("ZZ-TEST-edts-multi.mov", edts_multi_segment_mov(), DemuxError::UnsupportedEditList),
        ("ZZ-TEST-edts-rate.mov", edts_rate_change_mov(), DemuxError::UnsupportedEditList),
        ("ZZ-TEST-prores.mov", unsupported_codec_mov(), DemuxError::UnsupportedCodec),
    ] {
        let err = MovDemuxer::open(Cursor::new(bytes)).err().unwrap_or_else(|| panic!("{label} devait être refusé"));
        assert_eq!(err, expected_err, "{label}");
        assert_eq!(err.code(), ErrorCode::UnsupportedFormat, "{label}");
        let msg = err.to_string();
        assert!(!msg.is_empty() && !msg.contains("ZZ-TEST") && !msg.contains('\\') && !msg.contains('/'));
    }
}

#[test]
fn cf2b_3_given_corpus_mov_au_moins_50_cas_mutes_when_ouverts_then_erreurs_typees_sans_panique() {
    let samples = mov_samples();
    assert!(samples.len() >= 50, "le corpus MOV doit contenir au moins 50 cas (trouvé : {})", samples.len());

    for sample in samples {
        let result = MovDemuxer::open(Cursor::new(&sample.bytes));
        match sample.expected {
            MovExpected::Error(expected) => {
                let err = result.err().unwrap_or_else(|| panic!("{} devait échouer avec {:?}", sample.name, expected));
                assert_eq!(err, expected, "{}", sample.name);
                assert!(matches!(
                    err.code(),
                    ErrorCode::CorruptMedia | ErrorCode::LimitExceeded | ErrorCode::UnsupportedFormat
                ));
            }
            MovExpected::AnyError => {
                let err = result.err().unwrap_or_else(|| panic!("{} devait renvoyer une erreur", sample.name));
                assert!(matches!(
                    err.code(),
                    ErrorCode::CorruptMedia | ErrorCode::LimitExceeded | ErrorCode::UnsupportedFormat
                ));
            }
            MovExpected::NoPanic => {
                if let Ok(mut demux) = result {
                    // Si une mutation reste ouvrable, la lecture bornée de quelques paquets ne doit pas paniquer.
                    for _ in 0..8 {
                        if demux.next_packet().is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn cf2b_3_given_moov_superieur_a_8_mio_when_ouvert_then_moov_too_large_sans_allocation() {
    use std::io::{self, Read, Seek, SeekFrom};
    use utsushi_analyze::limits::MAX_DEMUX_MOOV_BYTES;

    // Lecteur virtuel annonçant un fichier contenant ftyp + un moov de 8 Mio + 1 octet sans rien allouer.
    struct VirtualBigMoov {
        prefix: Vec<u8>,
        total_len: u64,
        pos: u64,
    }

    impl Read for VirtualBigMoov {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut written = 0usize;
            for slot in buf.iter_mut() {
                if self.pos >= self.total_len {
                    break;
                }
                *slot = self.prefix.get(self.pos as usize).copied().unwrap_or(0);
                self.pos += 1;
                written += 1;
            }
            Ok(written)
        }
    }

    impl Seek for VirtualBigMoov {
        fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
            let next = match style {
                SeekFrom::Start(n) => n as i128,
                SeekFrom::End(d) => self.total_len as i128 + d as i128,
                SeekFrom::Current(d) => self.pos as i128 + d as i128,
            };
            if next < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek négatif"));
            }
            self.pos = next as u64;
            Ok(self.pos)
        }
    }

    let mut prefix = utsushi_analyze::corpus_mov::ftyp_mov();
    let moov_total = 16 + MAX_DEMUX_MOOV_BYTES + 1;
    prefix.extend_from_slice(&1u32.to_be_bytes());
    prefix.extend_from_slice(b"moov");
    prefix.extend_from_slice(&moov_total.to_be_bytes());
    let total_len = (utsushi_analyze::corpus_mov::ftyp_mov().len() as u64) + moov_total;

    let reader = VirtualBigMoov { prefix, total_len, pos: 0 };
    let err = MovDemuxer::open(reader).err().expect("moov > 8 Mio doit être refusé");
    assert_eq!(err, DemuxError::MoovTooLarge);
    assert_eq!(err.code(), ErrorCode::LimitExceeded);
}

#[test]
fn cf2b_3_given_annulation_en_cours_de_lecture_when_demux_abandonne_then_reouverture_propre() {
    let bytes = reference_mov_h264();
    let mut demux = MovDemuxer::open(Cursor::new(bytes.clone())).expect("ouverture 1");
    let _ = demux.next_packet().expect("paquet 0");
    let _ = demux.next_packet().expect("paquet 1");
    drop(demux);

    let mut demux2 = MovDemuxer::open(Cursor::new(bytes)).expect("ouverture 2 après annulation");
    let pkt = demux2.next_packet().expect("paquet 0 après réouverture").expect("présent");
    assert!(pkt.keyframe);
}
