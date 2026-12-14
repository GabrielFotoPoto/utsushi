//! Tests TDD du démultiplexeur MOV (sous-lot F.2b : CF2b-1, CF2b-2, CF2b-3).

use std::io::Cursor;

use utsushi_analyze::corpus_mov::{
    MovExpected, edts_multi_segment_mov, edts_rate_change_mov, fragmented_mov_moof, fragmented_mov_mvex,
    inconsistent_table_mov_cases, mov_samples, multi_stsd_description_mov, out_of_mdat_mov_cases, reference_mov_h264,
    reference_mov_hevc, unsupported_codec_mov,
};
use utsushi_analyze::{DemuxError, MovDemuxer};
use utsushi_ipc::{Codec, ErrorCode};

/// Vérifie qu'un paquet contient un NALU length-prefixed (4 octets BE) plausible pour le codec donné.
fn assert_plausible_nalu(codec: Codec, data: &[u8], keyframe: bool) {
    assert!(data.len() >= 6, "paquet trop court pour un NALU length-prefixed");
    let nalu_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    assert_eq!(nalu_len, data.len() - 4, "longueur NALU incohérente");
    match codec {
        Codec::H264 => {
            let hdr = data[4];
            assert_eq!(hdr & 0x80, 0, "forbidden_zero_bit H.264 non nul");
            let nal_type = hdr & 0x1F;
            let expected = if keyframe { 5 } else { 1 };
            assert_eq!(nal_type, expected, "type NALU H.264 inattendu (keyframe={keyframe})");
        }
        Codec::Hevc => {
            let b0 = data[4];
            let b1 = data[5];
            assert_eq!(b0 & 0x80, 0, "forbidden_zero_bit HEVC non nul");
            let nal_type = (b0 >> 1) & 0x3F;
            let tid_plus1 = b1 & 0x07;
            assert!(tid_plus1 >= 1, "nuh_temporal_id_plus1 HEVC nul");
            let expected = if keyframe { 19 } else { 1 };
            assert_eq!(nal_type, expected, "type NALU HEVC inattendu (keyframe={keyframe})");
        }
        other => panic!("codec inattendu : {other:?}"),
    }
}

/// Vérifie sans trier que la séquence de PTS (motif B-frame par triplets [I/P, P, B]) ne présente
/// aucune inversion ni doublon en ordre de présentation `(3m, 3m+2, 3m+1)`.
fn assert_monotonic_presentation_pts_without_sorting(pts_decode_order: &[i64]) {
    let (triplets, remainder) = pts_decode_order.as_chunks::<3>();
    assert!(remainder.is_empty());
    assert_eq!(pts_decode_order[0], 0, "la première image doit démarrer à 0 us");
    let mut prev_display_pts = i64::MIN;
    for triplet in triplets {
        // Ordre de décodage : (frame 0 = disp 0, frame 1 = disp 2, frame 2 = disp 1).
        for &display_pts in &[triplet[0], triplet[2], triplet[1]] {
            assert!(
                display_pts > prev_display_pts,
                "inversion ou doublon PTS en ordre de présentation : {prev_display_pts} -> {display_pts}"
            );
            prev_display_pts = display_pts;
        }
    }
}

#[test]
fn cf2b_1_given_zz_test_1080p_mov_h264_moov_fin_ctts_edts_when_lu_et_seek_5s_then_paquets_et_pts_valides() {
    let bytes = reference_mov_h264();
    let mut demux = MovDemuxer::open(Cursor::new(bytes)).expect("ouverture ZZ-TEST-1080p.mov H.264");

    let track = demux.track();
    assert_eq!(track.codec, Codec::H264);
    assert_eq!((track.width, track.height), (1920, 1080));
    assert!(!track.codec_private.is_empty());
    assert_eq!(demux.sample_count(), 300);

    let mut prev_dts = i64::MIN;
    let mut pts_list = Vec::with_capacity(300);
    let ctts_ticks = [1_000i64, 2_000, 0];
    let edts_ticks = 1_000i64;
    while let Some(pkt) = demux.next_packet().expect("lecture paquet H.264") {
        let i = pts_list.len();
        assert!(pkt.dts_us > prev_dts, "DTS non strictement croissant");
        prev_dts = pkt.dts_us;
        assert_plausible_nalu(Codec::H264, &pkt.data, pkt.keyframe);
        let expected_pts_us = ((i as i64) * 1_000 + ctts_ticks[i % 3] - edts_ticks) * 1_000_000 / 30_000;
        assert_eq!(pkt.pts_us, expected_pts_us, "PTS inattendu pour la trame {i}");
        pts_list.push(pkt.pts_us);
    }
    assert_eq!(pts_list.len(), 300);
    // Vérification sans tri : 0 inversion PTS en ordre de présentation, décalage edts appliqué (départ à 0).
    assert_monotonic_presentation_pts_without_sorting(&pts_list);

    // Seek à 5 s : repart de la dernière image clé <= 5 s, atteint pts >= 5 s et va jusqu'à fin de flux (None).
    let target_us = 5_000_000i64;
    demux.seek(target_us).expect("seek 5 s");
    let first_after_seek = demux.next_packet().expect("1er paquet après seek").expect("paquet présent");
    assert!(first_after_seek.keyframe, "le seek doit repartir sur une image clé");
    assert!(first_after_seek.discontinuity, "le 1er paquet après seek doit marquer la discontinuité");
    assert!(first_after_seek.pts_us <= target_us, "image clé après la cible");
    assert_plausible_nalu(Codec::H264, &first_after_seek.data, true);

    let mut reached_target = false;
    while let Some(pkt) = demux.next_packet().expect("lecture après seek") {
        assert!(!pkt.discontinuity);
        assert_plausible_nalu(Codec::H264, &pkt.data, pkt.keyframe);
        if pkt.pts_us >= target_us {
            reached_target = true;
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

    let mut prev_dts = i64::MIN;
    let mut pts_list = Vec::with_capacity(300);
    let ctts_ticks = [0i64, 1_000, -1_000];
    while let Some(pkt) = demux.next_packet().expect("lecture paquet HEVC") {
        let i = pts_list.len();
        assert!(pkt.dts_us > prev_dts, "DTS HEVC non strictement croissant");
        prev_dts = pkt.dts_us;
        assert_plausible_nalu(Codec::Hevc, &pkt.data, pkt.keyframe);
        let expected_pts_us = ((i as i64) * 1_000 + ctts_ticks[i % 3]) * 1_000_000 / 30_000;
        assert_eq!(pkt.pts_us, expected_pts_us, "PTS HEVC inattendu pour la trame {i}");
        pts_list.push(pkt.pts_us);
    }
    assert_eq!(pts_list.len(), 300);
    assert_monotonic_presentation_pts_without_sorting(&pts_list);

    let target_us = 5_000_000i64;
    demux.seek(target_us).expect("seek 5 s HEVC");
    let first = demux.next_packet().expect("1er paquet HEVC").expect("paquet présent");
    assert!(first.keyframe);
    assert!(first.discontinuity);
    assert!(first.pts_us <= target_us);
    assert_plausible_nalu(Codec::Hevc, &first.data, true);

    let mut reached_target = false;
    while let Some(pkt) = demux.next_packet().expect("lecture HEVC après seek") {
        assert!(!pkt.discontinuity);
        assert_plausible_nalu(Codec::Hevc, &pkt.data, pkt.keyframe);
        if pkt.pts_us >= target_us {
            reached_target = true;
        }
    }
    assert!(reached_target, "le seek HEVC à 5 s doit livrer une image pts >= 5 s");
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
        #[cfg(windows)]
        {
            let user_msg = utsushi_process::Failure::Reported(err.code()).user_message();
            assert!(!user_msg.is_empty() && !user_msg.contains("ZZ-TEST") && !user_msg.contains('\\'));
            assert!(user_msg.contains("format"), "message C104 inattendu : {user_msg}");
        }
    }
}

#[test]
fn cf2b_3_given_corpus_mov_au_moins_50_cas_mutes_when_ouverts_then_erreurs_typees_sans_panique() {
    let samples = mov_samples();
    assert!(samples.len() >= 50, "le corpus MOV doit contenir au moins 50 cas (trouvé : {})", samples.len());

    for sample in samples {
        let err = MovDemuxer::open(Cursor::new(&sample.bytes))
            .err()
            .unwrap_or_else(|| panic!("{} devait échouer avec CorruptMedia ou LimitExceeded", sample.name));
        match sample.expected {
            MovExpected::Error(expected) => {
                assert_eq!(err, expected, "{}", sample.name);
            }
            MovExpected::AnyError => {}
        }
        assert!(
            matches!(err.code(), ErrorCode::CorruptMedia | ErrorCode::LimitExceeded),
            "{} a renvoyé {:?} ({:?}) au lieu de CorruptMedia/LimitExceeded",
            sample.name,
            err.code(),
            err
        );
        let msg = err.to_string();
        assert!(!msg.is_empty() && !msg.contains("ZZ-TEST") && !msg.contains('\\') && !msg.contains('/'));
    }
}

#[test]
fn given_tables_incoherentes_stts_ctts_stsc_when_ouvert_then_corrupt_media() {
    for (name, bytes) in inconsistent_table_mov_cases() {
        let err = MovDemuxer::open(Cursor::new(bytes))
            .err()
            .unwrap_or_else(|| panic!("{name} devait être refusé pour table incohérente"));
        assert_eq!(err, DemuxError::IncompleteSampleTable, "{name}");
        assert_eq!(err.code(), ErrorCode::CorruptMedia, "{name}");
    }
}

#[test]
fn given_stsc_index_description_stsd_when_existant_ou_hors_bornes_then_unsupported_ou_corrupt() {
    // Cas 1 : MOV valide avec 2 descriptions stsd existantes, stsc pointe sur la 2e -> UnsupportedFormat.
    let err_existing = MovDemuxer::open(Cursor::new(multi_stsd_description_mov(2)))
        .err()
        .expect("une 2e description stsd existante doit renvoyer UnsupportedFormat");
    assert_eq!(err_existing, DemuxError::UnsupportedSampleDescription);
    assert_eq!(err_existing.code(), ErrorCode::UnsupportedFormat);

    // Cas 2 : index hors bornes (0 ou > stsd_entry_count) -> CorruptMedia.
    for (label, idx) in [("index-0", 0u32), ("index-3-hors-bornes", 3u32)] {
        let err_oob = MovDemuxer::open(Cursor::new(multi_stsd_description_mov(idx)))
            .err()
            .unwrap_or_else(|| panic!("{label} devait échouer en CorruptMedia"));
        assert_eq!(err_oob, DemuxError::IncompleteSampleTable, "{label}");
        assert_eq!(err_oob.code(), ErrorCode::CorruptMedia, "{label}");
    }
}

#[test]
fn given_echantillon_hors_mdat_when_ouvert_then_sample_out_of_bounds() {
    for (name, bytes) in out_of_mdat_mov_cases() {
        let err = MovDemuxer::open(Cursor::new(bytes))
            .err()
            .unwrap_or_else(|| panic!("{name} devait être refusé (hors mdat)"));
        assert_eq!(err, DemuxError::SampleOutOfBounds, "{name}");
        assert_eq!(err.code(), ErrorCode::CorruptMedia, "{name}");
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
