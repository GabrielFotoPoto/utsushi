//! Tests d'intégration du démultiplexeur MKV (sous-lot F.2c : CF2c-1 à CF2c-4).

use std::collections::HashSet;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;

use utsushi_analyze::corpus_mkv::{
    MkvExpected, SynthVideoTrack, ebml_elem, ebml_elem_declared_size, ebml_header, ebml_uint, make_block_payload,
    make_info, make_video_track_entry, mkv_samples, reference_mkv_h264, reference_mkv_header_strip, reference_mkv_hevc,
    reference_mkv_with_attachments_and_ass,
};
use utsushi_analyze::demux::DemuxError;
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::limits::{MAX_DEMUX_OPEN_ELEMENTS, MAX_DEMUX_STEP_ELEMENTS, MAX_INDEX_BYTES, MAX_INDEX_ENTRIES};
use utsushi_ipc::{Codec, ErrorCode};

/// Lecteur instrumenté qui échoue si une lecture touche une plage interdite (preuve CF2c-3).
struct GuardedReader {
    inner: Cursor<Vec<u8>>,
    forbidden: Range<u64>,
    touched_forbidden: bool,
}

impl GuardedReader {
    fn new(bytes: Vec<u8>, forbidden: Range<u64>) -> Self {
        Self { inner: Cursor::new(bytes), forbidden, touched_forbidden: false }
    }
}

impl Read for GuardedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let n = self.inner.read(buf)?;
        let end = start + n as u64;
        if n > 0 && start < self.forbidden.end && end > self.forbidden.start {
            self.touched_forbidden = true;
        }
        Ok(n)
    }
}

impl Seek for GuardedReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Lecteur qui simule une annulation (`ErrorKind::Interrupted`) après `cancel_after` lectures.
struct CancellingReader {
    inner: Cursor<Vec<u8>>,
    reads: usize,
    cancel_after: usize,
}

impl Read for CancellingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.reads >= self.cancel_after {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "annulé"));
        }
        self.reads += 1;
        self.inner.read(buf)
    }
}

impl Seek for CancellingReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

// --- CF2c-1 : lecture et seek par Cues (H.264, HEVC, B-frames, header stripping <= 64 o) ------------

#[test]
fn cf2c_1_given_mkv_h264_et_hevc_when_lecture_et_seek_5s_via_cues_then_paquets_et_pts_exact() {
    for (codec_attendu, bytes) in [(Codec::H264, reference_mkv_h264()), (Codec::Hevc, reference_mkv_hevc())] {
        let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("ouverture MKV de référence");
        let cfg = demux.video_config();
        assert_eq!(cfg.codec, codec_attendu);
        assert_eq!((cfg.width, cfg.height), (1920, 1080));
        assert_eq!(cfg.duration_us, 8_000_000);
        assert!(!cfg.codec_private.is_empty());
        assert_eq!(demux.cues_count(), 4);

        // Lecture complète jusqu'à Eos (4 clusters * 3 trames = 12 paquets).
        let mut packets = Vec::new();
        while let Some(pkt) = demux.next_packet().expect("lecture paquet") {
            packets.push(pkt);
        }
        assert_eq!(packets.len(), 12);
        assert!(packets[0].is_keyframe);
        assert!(!packets[0].discontinuity);
        assert_eq!(packets[0].pts_us, 0);
        assert_eq!(packets[0].dts_us, None);
        // Vérifie la présence de B-frames (cluster 0 : 0 ms, 1000 ms, 500 ms -> réordonnables sans doublon).
        assert_eq!(packets[1].pts_us, 1_000_000);
        assert_eq!(packets[2].pts_us, 500_000);
        // Après tri par PTS (comme le ferait le décodeur), 0 inversion et 12 PTS strictement croissants.
        let mut sorted_pts: Vec<i64> = packets.iter().map(|p| p.pts_us).collect();
        sorted_pts.sort_unstable();
        assert!(sorted_pts.windows(2).all(|w| w[0] < w[1]), "PTS en doublon ou inversés : {sorted_pts:?}");

        // Seek à 5 s : doit se positionner via Cues sur le cluster <= 5 s (4 s) et livrer une image >= 5 s.
        demux.seek(5_000_000).expect("seek à 5 s");
        let first_after_seek = demux.next_packet().expect("1er paquet après seek").expect("paquet attendu");
        assert!(first_after_seek.is_keyframe, "le seek doit repartir sur une image clé");
        assert!(first_after_seek.discontinuity, "le 1er paquet après seek doit marquer discontinuity");
        assert_eq!(first_after_seek.pts_us, 4_000_000);
        let second_after_seek = demux.next_packet().expect("2e paquet après seek").expect("paquet attendu");
        assert!(!second_after_seek.discontinuity);
        assert!(second_after_seek.pts_us >= 5_000_000, "pts attendu >= 5 s, obtenu {}", second_after_seek.pts_us);
    }
}

#[test]
fn cf2c_1_given_mkv_avec_header_stripping_4_octets_when_lu_then_prefixe_reinjecte_dans_chaque_paquet() {
    let bytes = reference_mkv_header_strip();
    let mut demux = MkvDemuxer::open(Cursor::new(bytes)).expect("ouverture MKV header stripping");
    let pkt = demux.next_packet().expect("lecture paquet").expect("paquet attendu");
    assert!(pkt.data.starts_with(&[0x00, 0x00, 0x00, 0x01]), "préfixe header stripping manquant");
    assert_eq!(&pkt.data[4..], &[0x65, 0x00, 0x00, 0xAA]);
}

// --- CF2c-2 : refus zlib, chiffrement, header stripping > 64 o et lacing vidéo ---------------------

#[test]
fn cf2c_2_given_encodages_interdits_et_lacing_video_when_ouverts_then_refus_propre() {
    let samples = mkv_samples();
    let check_sample = |name: &str, expected_code: ErrorCode| {
        let sample = samples.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} absent"));
        let err = MkvDemuxer::open(Cursor::new(sample.bytes.clone()))
            .err()
            .unwrap_or_else(|| panic!("{name} aurait dû être refusé à l'ouverture"));
        assert_eq!(err.code(), expected_code, "{name} : erreur obtenue {err:?}");
    };

    check_sample("ZZ-TEST-zlib.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-zlib-defaut.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-chiffrement-type.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-chiffrement-element.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-strip-geante-65.mkv", ErrorCode::LimitExceeded);
    check_sample("ZZ-TEST-lacing-xiph.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-lacing-fixed.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-lacing-ebml.mkv", ErrorCode::UnsupportedFormat);
    check_sample("ZZ-TEST-lacing-blockgroup.mkv", ErrorCode::UnsupportedFormat);
}

#[test]
fn cf2c_2_given_lacing_video_sur_second_bloc_when_lu_then_refus_au_paquet() {
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 33, 0x02, &[0x01, 0x41])));
    let mut seg = make_info(1_000_000, 1_000.0);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let mut demux = MkvDemuxer::open(Cursor::new(mkv)).expect("ouverture OK quand le 1er bloc n'est pas lacé");
    assert!(demux.next_packet().expect("1er paquet OK").is_some());
    let err = demux.next_packet().unwrap_err();
    assert_eq!(err, DemuxError::UnsupportedLacing);
    assert_eq!(err.code(), ErrorCode::UnsupportedFormat);
    assert_eq!(err.to_string(), "l'entrelacement vidéo MKV n'est pas pris en charge");
    assert_eq!(demux.next_packet().expect("arrêt propre après lacing au paquet"), None);
}

#[test]
fn cf2c_2_given_premier_bloc_video_lace_apres_audio_et_cluster_when_ouvert_then_refus_ouverture() {
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    // 1er Cluster : 70 blocs audio (piste 2), aucun bloc vidéo.
    let mut c1 = ebml_uint(0xE7, 0);
    for i in 0..70i16 {
        c1.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(2, i, 0x80, &[0x11, 0x22])));
    }
    // 2e Cluster : premier bloc vidéo (piste 1) lacé (flags = 0x82).
    let mut c2 = ebml_uint(0xE7, 1000);
    c2.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x82, &[0x65, 0x01])));

    let mut seg = make_info(1_000_000, 2_000.0);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &c1));
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &c2));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    assert_eq!(MkvDemuxer::open(Cursor::new(mkv)).err(), Some(DemuxError::UnsupportedLacing));
}

#[test]
fn cf2c_2_given_sondage_premier_bloc_video_depasse_borne_when_ouvert_then_limit_exceeded() {
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut c1 = ebml_uint(0xE7, 0);
    for _ in 0..=MAX_DEMUX_STEP_ELEMENTS {
        c1.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(2, 0, 0x80, &[0x11])));
    }
    c1.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));

    let mut seg = make_info(1_000_000, 2_000.0);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &c1));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    assert_eq!(MkvDemuxer::open(Cursor::new(mkv)).err(), Some(DemuxError::LimitExceeded));
}

// --- CF2c-3 : pièces jointes (polices) et sous-titres ASS sautés sans lecture en mémoire -----------

#[test]
fn cf2c_3_given_mkv_avec_attachments_et_ass_when_ouvert_et_lu_then_attachments_sautes_sans_lecture_memoire() {
    let (bytes, forbidden_range) = reference_mkv_with_attachments_and_ass();
    let reader = GuardedReader::new(bytes, forbidden_range);
    let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV avec Attachments + ASS");
    assert_eq!(demux.attachments_skipped(), 1);
    let mut count = 0usize;
    while demux.next_packet().expect("lecture paquet").is_some() {
        count += 1;
    }
    assert_eq!(count, 12);
    // Récupère le lecteur instrumenté pour prouver qu'aucun octet du corps de Attachments n'a été lu.
    let reader = demux.into_inner();
    assert!(!reader.touched_forbidden, "le corps de Attachments a été lu en mémoire (violation CF2c-3)");
}

// --- CF2c-4 : corpus >= 50 MKV mutés (erreurs typées, 0 panique, annulation) -----------------------

#[test]
fn cf2c_4_given_corpus_au_moins_50_mkv_mutes_when_ouverts_et_lus_then_erreurs_typees_et_zero_panique() {
    let corpus = mkv_samples();
    assert!(corpus.len() >= 50, "au moins 50 MKV mutés attendus, obtenu {}", corpus.len());
    let noms: HashSet<_> = corpus.iter().map(|s| s.name).collect();
    assert_eq!(noms.len(), corpus.len(), "noms en double dans le corpus MKV");

    for sample in corpus {
        let res = MkvDemuxer::open(Cursor::new(sample.bytes)).and_then(|mut d| {
            let mut n = 0usize;
            while d.next_packet()?.is_some() {
                n += 1;
                assert!(n < 1024, "{} : boucle de paquets", sample.name);
            }
            Ok(())
        });
        match (sample.expected, res) {
            (MkvExpected::Error(attendue), Err(obtenue)) => {
                assert_eq!(attendue, obtenue, "{}", sample.name);
            }
            (MkvExpected::AnyError, Err(_)) => {}
            (attendu, obtenu) => panic!("{} : attendu {attendu:?}, obtenu {obtenu:?}", sample.name),
        }
        if let Err(err) = res {
            let _code = err.code();
            let msg = err.to_string();
            assert!(!msg.is_empty() && !msg.contains(['\\', '/']), "{} : message invalide", sample.name);
        }
    }
}

#[test]
fn cf2c_4_given_lecture_annulee_when_io_interrupted_then_erreur_cancelled_sans_panique() {
    let bytes = reference_mkv_h264();
    for cancel_after in [0usize, 5, 20] {
        let reader = CancellingReader { inner: Cursor::new(bytes.clone()), reads: 0, cancel_after };
        let res = MkvDemuxer::open(reader).and_then(|mut d| {
            while d.next_packet()?.is_some() {}
            Ok(())
        });
        assert_eq!(res, Err(DemuxError::Cancelled));
    }
}

#[test]
fn cf2c_4_given_horodatage_i64_min_when_lu_then_erreur_invalid_timestamp_sans_panique() {
    // (-32768 * 281_474_976_710_656_000) / 1000 == i64::MIN : ne doit jamais paniquer dans abs().
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, i16::MIN, 0x80, &[0x65, 0x01])));
    let mut seg = make_info(281_474_976_710_656_000, 1.0);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&ebml_elem(0x1F43_B675, &cluster_body));
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let mut demux = MkvDemuxer::open(Cursor::new(mkv)).expect("ouverture OK");
    assert_eq!(demux.next_packet().unwrap_err(), DemuxError::InvalidTimestamp);
}

#[test]
fn cf2c_4_given_plusieurs_cues_depassant_plafonds_cumules_when_ouverts_then_index_too_large() {
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);

    // Cas 1 : deux Cues de 50 001 entrées chacun => 100 002 entrées cumulées (> MAX_INDEX_ENTRIES).
    let half_entries = (MAX_INDEX_ENTRIES as usize / 2) + 1;
    let mut half_cues_body = Vec::with_capacity(half_entries * 2);
    for _ in 0..half_entries {
        half_cues_body.extend_from_slice(&[0xBB, 0x80]);
    }
    let half_cues = ebml_elem(0x1C53_BB6B, &half_cues_body);
    let mut seg_entries = make_info(1_000_000, 1_000.0);
    seg_entries.extend_from_slice(&tracks);
    seg_entries.extend_from_slice(&half_cues);
    seg_entries.extend_from_slice(&half_cues);
    seg_entries.extend_from_slice(&cluster);
    let mut mkv_entries = ebml_header("matroska");
    mkv_entries.extend_from_slice(&ebml_elem(0x1853_8067, &seg_entries));
    assert_eq!(MkvDemuxer::open(Cursor::new(mkv_entries)).err(), Some(DemuxError::IndexTooLarge));

    // Cas 2 : deux Cues de (4 Mio + 1) octets chacun => > 8 Mio cumulés (> MAX_INDEX_BYTES).
    let half_bytes = (MAX_INDEX_BYTES / 2) + 1;
    let void_payload = vec![0u8; (half_bytes as usize) - 5];
    let first_cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xEC, &void_payload));
    let second_cues = ebml_elem_declared_size(0x1C53_BB6B, half_bytes, &[0xBB, 0x80]);
    let mut seg_bytes = make_info(1_000_000, 1_000.0);
    seg_bytes.extend_from_slice(&tracks);
    seg_bytes.extend_from_slice(&first_cues);
    seg_bytes.extend_from_slice(&second_cues);
    seg_bytes.extend_from_slice(&cluster);
    let mut mkv_bytes = ebml_header("matroska");
    mkv_bytes.extend_from_slice(&ebml_elem(0x1853_8067, &seg_bytes));
    assert_eq!(MkvDemuxer::open(Cursor::new(mkv_bytes)).err(), Some(DemuxError::IndexTooLarge));
}

#[test]
fn cf2c_3_given_cue_et_seekhead_pointant_dans_attachments_when_ouverts_then_refuses_sans_lire_piece_jointe() {
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let info = make_info(1_000_000, 1_000.0);
    let fake_font = vec![0xF0u8; 4096];
    let attachments = ebml_elem(0x1941_A469, &fake_font);
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);

    // Cas 1 : CueClusterPosition pointe au milieu du corps de Attachments.
    let att_rel_start = (info.len() + tracks.len()) as u64;
    let att_body_rel = att_rel_start + 64;
    let mut tp = ebml_uint(0xF7, 1);
    tp.extend_from_slice(&ebml_uint(0xF1, att_body_rel));
    let mut cp = ebml_uint(0xB3, 0);
    cp.extend_from_slice(&ebml_elem(0xB7, &tp));
    let cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xBB, &cp));

    let mut seg = Vec::new();
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&attachments);
    seg.extend_from_slice(&cues);
    seg.extend_from_slice(&cluster);
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let marker = [0x19u8, 0x41, 0xA4, 0x69];
    let pos = mkv.windows(4).position(|w| w == marker).expect("Attachments absent");
    let vint_len = mkv[pos + 4].leading_zeros() as usize + 1;
    let forbidden = ((pos + 4 + vint_len) as u64)..((pos + 4 + vint_len + fake_font.len()) as u64);

    let mut reader = GuardedReader::new(mkv, forbidden);
    let res = MkvDemuxer::open(&mut reader).and_then(|mut d| {
        d.seek(0)?;
        let _ = d.next_packet()?;
        Ok(())
    });
    assert_eq!(res.err(), Some(DemuxError::MalformedData));
    assert!(!reader.touched_forbidden, "le corps de Attachments a été lu via Cues (violation CF2c-3)");

    // Cas 2 : SeekHead pointe ID_CUES au milieu du corps de Attachments.
    let sh_placeholder = 48usize;
    let att_rel_start_2 = (sh_placeholder + info.len() + tracks.len()) as u64;
    let mut sh_entry = ebml_elem(0x53AB, &0x1C53_BB6Bu32.to_be_bytes());
    sh_entry.extend_from_slice(&ebml_uint(0x53AC, att_rel_start_2 + 64));
    let mut seekhead = ebml_elem(0x114D_9B74, &ebml_elem(0x4DBB, &sh_entry));
    let pad = sh_placeholder - seekhead.len() - 2;
    seekhead.push(0xEC);
    seekhead.push((pad as u8) | 0x80);
    seekhead.resize(sh_placeholder, 0);

    let mut seg2 = Vec::new();
    seg2.extend_from_slice(&seekhead);
    seg2.extend_from_slice(&info);
    seg2.extend_from_slice(&tracks);
    seg2.extend_from_slice(&attachments);
    seg2.extend_from_slice(&cluster);
    let mut mkv2 = ebml_header("matroska");
    mkv2.extend_from_slice(&ebml_elem(0x1853_8067, &seg2));

    let pos2 = mkv2.windows(4).position(|w| w == marker).expect("Attachments absent");
    let vint_len2 = mkv2[pos2 + 4].leading_zeros() as usize + 1;
    let forbidden2 = ((pos2 + 4 + vint_len2) as u64)..((pos2 + 4 + vint_len2 + fake_font.len()) as u64);

    let mut reader2 = GuardedReader::new(mkv2, forbidden2);
    assert_eq!(MkvDemuxer::open(&mut reader2).err(), Some(DemuxError::MalformedData));
    assert!(!reader2.touched_forbidden, "le corps de Attachments a été lu via SeekHead (violation CF2c-3)");
}

#[test]
fn cf2c_3_given_attachments_inconnu_apres_cluster_when_cues_ou_seekhead_pointe_dedans_then_refus_sans_lecture() {
    let info = make_info(1_000_000, 2_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);
    let fake_font = vec![0xCCu8; 512];
    let attachments = ebml_elem(0x1941_A469, &fake_font);

    // Cas 1 : Attachments placé APRÈS Cluster (inconnu de SeekHead) ; Cues pointe dans son corps.
    let cue_placeholder = 64usize;
    let att_rel_start = (info.len() + tracks.len() + cue_placeholder + cluster.len()) as u64;
    let mut tp = ebml_uint(0xF7, 1);
    tp.extend_from_slice(&ebml_uint(0xF1, att_rel_start + 64));
    let mut cp = ebml_uint(0xB3, 0);
    cp.extend_from_slice(&ebml_elem(0xB7, &tp));
    let mut cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xBB, &cp));
    let pad = cue_placeholder - cues.len() - 2;
    cues.push(0xEC);
    cues.push((pad as u8) | 0x80);
    cues.resize(cue_placeholder, 0);

    let mut seg = Vec::new();
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&cues);
    seg.extend_from_slice(&cluster);
    seg.extend_from_slice(&attachments);
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let marker = [0x19u8, 0x41, 0xA4, 0x69];
    let pos = mkv.windows(4).position(|w| w == marker).expect("Attachments absent");
    let vint_len = mkv[pos + 4].leading_zeros() as usize + 1;
    let forbidden = ((pos + 4 + vint_len) as u64)..((pos + 4 + vint_len + fake_font.len()) as u64);

    let mut reader = GuardedReader::new(mkv, forbidden);
    let res = MkvDemuxer::open(&mut reader).and_then(|mut d| {
        d.seek(0)?;
        let _ = d.next_packet()?;
        Ok(())
    });
    assert_eq!(res.err(), Some(DemuxError::MalformedData));
    assert!(!reader.touched_forbidden, "le corps de Attachments inconnu a été lu via Cues (violation CF2c-3)");

    // Cas 2 : Attachments placé APRÈS Cluster (inconnu de SeekHead) ; SeekHead pointe ID_CUES dans son corps.
    let sh_placeholder = 48usize;
    let att_rel_start_2 = (sh_placeholder + info.len() + tracks.len() + cluster.len()) as u64;
    let mut sh_entry = ebml_elem(0x53AB, &0x1C53_BB6Bu32.to_be_bytes());
    sh_entry.extend_from_slice(&ebml_uint(0x53AC, att_rel_start_2 + 64));
    let mut seekhead = ebml_elem(0x114D_9B74, &ebml_elem(0x4DBB, &sh_entry));
    let pad2 = sh_placeholder - seekhead.len() - 2;
    seekhead.push(0xEC);
    seekhead.push((pad2 as u8) | 0x80);
    seekhead.resize(sh_placeholder, 0);

    let mut seg2 = Vec::new();
    seg2.extend_from_slice(&seekhead);
    seg2.extend_from_slice(&info);
    seg2.extend_from_slice(&tracks);
    seg2.extend_from_slice(&cluster);
    seg2.extend_from_slice(&attachments);
    let mut mkv2 = ebml_header("matroska");
    mkv2.extend_from_slice(&ebml_elem(0x1853_8067, &seg2));

    let pos2 = mkv2.windows(4).position(|w| w == marker).expect("Attachments absent");
    let vint_len2 = mkv2[pos2 + 4].leading_zeros() as usize + 1;
    let forbidden2 = ((pos2 + 4 + vint_len2) as u64)..((pos2 + 4 + vint_len2 + fake_font.len()) as u64);

    let mut reader2 = GuardedReader::new(mkv2, forbidden2);
    assert_eq!(MkvDemuxer::open(&mut reader2).err(), Some(DemuxError::MalformedData));
    assert!(!reader2.touched_forbidden, "le corps de Attachments inconnu a été lu via SeekHead (violation CF2c-3)");
}

#[test]
fn cf2c_3_given_trop_delements_premier_niveau_segment_when_ouvert_then_limit_exceeded() {
    let info = make_info(1_000_000, 1_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );
    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);

    let mut seg = Vec::new();
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&cluster);
    for _ in 0..=MAX_DEMUX_OPEN_ELEMENTS {
        seg.extend_from_slice(&[0xEC, 0x80]); // Void 0 octet au premier niveau
    }
    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    assert_eq!(MkvDemuxer::open(Cursor::new(mkv)).err(), Some(DemuxError::LimitExceeded));
}

#[test]
fn cf2c_1_given_seek_refuse_when_lecture_reprend_then_etat_et_curseur_inchanges() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct ControllableReader {
        inner: Cursor<Vec<u8>>,
        fail_next_read: Rc<Cell<bool>>,
    }
    impl Read for ControllableReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.fail_next_read.replace(false) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "erreur seek simulée"));
            }
            self.inner.read(buf)
        }
    }
    impl Seek for ControllableReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    let fail_flag = Rc::new(Cell::new(false));
    let reader = ControllableReader { inner: Cursor::new(reference_mkv_h264()), fail_next_read: Rc::clone(&fail_flag) };
    let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV référence");

    let first = demux.next_packet().expect("1er paquet").expect("paquet attendu");
    assert_eq!(first.pts_us, 0);

    // Arme une erreur sur la lecture d'en-tête pendant seek(5_000_000).
    fail_flag.set(true);
    assert_eq!(demux.seek(5_000_000), Err(DemuxError::Cancelled));

    // La lecture doit continuer exactement sur le 2e paquet du 1er cluster, sans discontinuité.
    let second = demux.next_packet().expect("2e paquet après seek refusé").expect("paquet attendu");
    assert_eq!(second.pts_us, 1_000_000);
    assert!(!second.discontinuity, "un seek refusé ne doit pas poser discontinuity");
    let third = demux.next_packet().expect("3e paquet après seek refusé").expect("paquet attendu");
    assert_eq!(third.pts_us, 500_000);
}

#[test]
fn cf2c_1_given_seek_et_restauration_curseur_en_echec_when_suite_appelee_then_etat_inutilisable_sans_panique() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct FailingRestoreReader {
        inner: Cursor<Vec<u8>>,
        fail_next_read: Rc<Cell<bool>>,
        fail_restore_seek: Rc<Cell<bool>>,
    }
    impl Read for FailingRestoreReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.fail_next_read.replace(false) {
                // Arme l'échec du seek de restauration immédiatement après l'échec de lecture.
                self.fail_restore_seek.set(true);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "erreur seek simulée"));
            }
            self.inner.read(buf)
        }
    }
    impl Seek for FailingRestoreReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if self.fail_restore_seek.replace(false) {
                return Err(io::Error::other("échec restauration curseur"));
            }
            self.inner.seek(pos)
        }
    }

    let fail_read = Rc::new(Cell::new(false));
    let fail_restore = Rc::new(Cell::new(false));
    let reader = FailingRestoreReader {
        inner: Cursor::new(reference_mkv_h264()),
        fail_next_read: Rc::clone(&fail_read),
        fail_restore_seek: Rc::clone(&fail_restore),
    };
    let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV référence");
    let first = demux.next_packet().expect("1er paquet").expect("paquet attendu");
    assert_eq!(first.pts_us, 0);

    // seek() échoue sur la lecture d'en-tête PUIS la restauration du curseur échoue à son tour.
    fail_read.set(true);
    assert_eq!(demux.seek(5_000_000), Err(DemuxError::Io(io::ErrorKind::Other)));

    // L'état est marqué inutilisable : aucun appel ultérieur ne lit à une position incohérente ni ne panique.
    assert_eq!(demux.next_packet(), Err(DemuxError::Io(io::ErrorKind::Other)));
    assert_eq!(demux.seek(0), Err(DemuxError::Io(io::ErrorKind::Other)));
}

#[test]
fn cf2c_1_given_seek_initial_deplace_puis_echoue_when_restauration_ok_ou_ko_then_coherent_ou_poisoned() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct MovingFailingSeekReader {
        inner: Cursor<Vec<u8>>,
        fail_initial_seek: Rc<Cell<bool>>,
        fail_restore_seek: Rc<Cell<bool>>,
    }
    impl Read for MovingFailingSeekReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }
    impl Seek for MovingFailingSeekReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if self.fail_initial_seek.replace(false) {
                let _ = self.inner.seek(pos);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "seek initial deplace puis echoue"));
            }
            if self.fail_restore_seek.replace(false) {
                return Err(io::Error::other("echec restauration apres seek initial"));
            }
            self.inner.seek(pos)
        }
    }

    // Cas 1 : restauration reussie -> l'etat et la position restent coherents.
    let fail_initial = Rc::new(Cell::new(false));
    let fail_restore = Rc::new(Cell::new(false));
    let reader = MovingFailingSeekReader {
        inner: Cursor::new(reference_mkv_h264()),
        fail_initial_seek: Rc::clone(&fail_initial),
        fail_restore_seek: Rc::clone(&fail_restore),
    };
    let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV reference");
    let first = demux.next_packet().expect("1er paquet").expect("paquet attendu");
    assert_eq!(first.pts_us, 0);

    fail_initial.set(true);
    assert_eq!(demux.seek(5_000_000), Err(DemuxError::Cancelled));

    let second = demux.next_packet().expect("2e paquet apres seek restaure").expect("paquet attendu");
    assert_eq!(second.pts_us, 1_000_000);
    assert!(!second.discontinuity, "un seek refuse ne doit pas poser discontinuity");
    let third = demux.next_packet().expect("3e paquet apres seek restaure").expect("paquet attendu");
    assert_eq!(third.pts_us, 500_000);

    // Cas 2 : restauration en echec -> demultiplexeur empoisonne.
    let fail_initial_2 = Rc::new(Cell::new(false));
    let fail_restore_2 = Rc::new(Cell::new(false));
    let reader_2 = MovingFailingSeekReader {
        inner: Cursor::new(reference_mkv_h264()),
        fail_initial_seek: Rc::clone(&fail_initial_2),
        fail_restore_seek: Rc::clone(&fail_restore_2),
    };
    let mut demux_2 = MkvDemuxer::open(reader_2).expect("ouverture MKV reference");
    let first_2 = demux_2.next_packet().expect("1er paquet").expect("paquet attendu");
    assert_eq!(first_2.pts_us, 0);

    fail_initial_2.set(true);
    fail_restore_2.set(true);
    assert_eq!(demux_2.seek(5_000_000), Err(DemuxError::Io(io::ErrorKind::Other)));
    assert_eq!(demux_2.next_packet(), Err(DemuxError::Io(io::ErrorKind::Other)));
    assert_eq!(demux_2.seek(0), Err(DemuxError::Io(io::ErrorKind::Other)));
}

#[test]
fn cf2c_1_given_seek_saut_element_echoue_dans_next_packet_when_suite_ou_seek_appele_then_poisoned_sans_lecture() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct FailingSkipSeekReader {
        inner: Cursor<Vec<u8>>,
        fail_next_seek: Rc<Cell<bool>>,
        reads: Rc<Cell<usize>>,
        seeks: Rc<Cell<usize>>,
    }
    impl Read for FailingSkipSeekReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            self.inner.read(buf)
        }
    }
    impl Seek for FailingSkipSeekReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks.set(self.seeks.get() + 1);
            if self.fail_next_seek.replace(false) {
                let _ = self.inner.seek(pos);
                return Err(io::Error::new(io::ErrorKind::Interrupted, "seek saut element echoue apres deplacement"));
            }
            self.inner.seek(pos)
        }
    }

    let info = make_info(1_000_000, 2_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );

    let mut cluster_body = ebml_uint(0xE7, 0);
    // Element Void (0xEC) saute par seek_to(end) dans next_packet().
    cluster_body.extend_from_slice(&ebml_elem(0xEC, &[0u8; 16]));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 1000, 0x00, &[0x41, 0x02])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);

    let cluster_rel = (info.len() + tracks.len()) as u64;
    let mut cp = ebml_uint(0xB3, 0);
    let mut ctp = ebml_uint(0xF7, 1);
    ctp.extend_from_slice(&ebml_uint(0xF1, cluster_rel));
    cp.extend_from_slice(&ebml_elem(0xB7, &ctp));
    let cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xBB, &cp));

    let mut seg = Vec::new();
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&cluster);
    seg.extend_from_slice(&cues);

    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let fail_next_seek = Rc::new(Cell::new(false));
    let reads = Rc::new(Cell::new(0));
    let seeks = Rc::new(Cell::new(0));
    let reader = FailingSkipSeekReader {
        inner: Cursor::new(mkv),
        fail_next_seek: Rc::clone(&fail_next_seek),
        reads: Rc::clone(&reads),
        seeks: Rc::clone(&seeks),
    };
    let mut demux = MkvDemuxer::open(reader).expect("ouverture MKV avec Void dans Cluster");

    // Declenche l'echec du Seek lors du saut de l'element Void dans next_packet().
    fail_next_seek.set(true);
    assert_eq!(demux.next_packet(), Err(DemuxError::Cancelled));

    // L'appel suivant a next_packet() doit renvoyer l'erreur sans aucune lecture ni seek.
    reads.set(0);
    seeks.set(0);
    assert_eq!(demux.next_packet(), Err(DemuxError::Cancelled));
    assert_eq!(reads.get(), 0, "aucune lecture ne doit avoir lieu sur un demux empoisonne");
    assert_eq!(seeks.get(), 0, "aucun seek ne doit avoir lieu sur un demux empoisonne");

    // seek() doit aussi renvoyer l'erreur sans restaurer une position perimee ni toucher au lecteur.
    assert_eq!(demux.seek(0), Err(DemuxError::Cancelled));
    assert_eq!(reads.get(), 0, "seek() ne doit pas lire sur un demux empoisonne");
    assert_eq!(seeks.get(), 0, "seek() ne doit pas restaurer ni deplacer le lecteur apres empoisonnement");
}

#[test]
fn cf2c_3_given_cluster_taille_inconnue_suivi_cues_when_ouvert_then_ok_et_zero_lecture_offset_non_verifie() {
    let info = make_info(1_000_000, 2_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &[0x01, 0x64, 0x00, 0x28],
            width: 1280,
            height: 720,
            content_encodings: None,
        }),
    );

    // Cluster de taille inconnue (ID 0x1F43B675, taille VINT 0xFF = inconnue) avec 2 paquets.
    let mut unknown_cluster = vec![0x1F, 0x43, 0xB6, 0x75, 0xFF];
    unknown_cluster.extend_from_slice(&ebml_uint(0xE7, 0));
    unknown_cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01])));
    unknown_cluster.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 1000, 0x00, &[0x41, 0x02])));

    // Cas A : SeekHead en tête pointant vers Cues situé APRÈS le Cluster de taille inconnue.
    let sh_placeholder = 48usize;
    let cluster_rel = (sh_placeholder + info.len() + tracks.len()) as u64;
    let cues_rel = cluster_rel + unknown_cluster.len() as u64;

    let mut sh_entry = ebml_elem(0x53AB, &0x1C53_BB6Bu32.to_be_bytes());
    sh_entry.extend_from_slice(&ebml_uint(0x53AC, cues_rel));
    let mut seekhead = ebml_elem(0x114D_9B74, &ebml_elem(0x4DBB, &sh_entry));
    let pad = sh_placeholder - seekhead.len() - 2;
    seekhead.push(0xEC);
    seekhead.push((pad as u8) | 0x80);
    seekhead.resize(sh_placeholder, 0);

    let mut cp = ebml_uint(0xB3, 0);
    let mut ctp = ebml_uint(0xF7, 1);
    ctp.extend_from_slice(&ebml_uint(0xF1, cluster_rel));
    cp.extend_from_slice(&ebml_elem(0xB7, &ctp));
    let cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xBB, &cp));

    let mut seg = Vec::new();
    seg.extend_from_slice(&seekhead);
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&unknown_cluster);
    let cues_offset_in_seg = seg.len() as u64;
    seg.extend_from_slice(&cues);

    let hdr = ebml_header("matroska");
    let seg_elem = ebml_elem(0x1853_8067, &seg);
    let seg_header_len = (seg_elem.len() - seg.len()) as u64;
    let cues_abs_start = hdr.len() as u64 + seg_header_len + cues_offset_in_seg;
    let cues_abs_end = cues_abs_start + cues.len() as u64;

    let mut mkv = hdr;
    mkv.extend_from_slice(&seg_elem);

    let reader = GuardedReader::new(mkv, cues_abs_start..cues_abs_end);
    let demux = MkvDemuxer::open(reader).expect("MKV avec Cluster de taille inconnue + Cues doit s'ouvrir");
    assert_eq!(demux.cues_count(), 0, "Cues après un Cluster de taille inconnue doit être ignoré");

    // Vérifie 0 lecture dans la plage du Cues non vérifiable pendant open().
    let reader_after_open = demux.into_inner();
    assert!(!reader_after_open.touched_forbidden, "aucun octet du Cues non vérifiable ne doit être lu à l'ouverture");

    // Rouvre pour vérifier lecture complète et seek cohérent.
    let mut demux = MkvDemuxer::open(Cursor::new(reader_after_open.inner.into_inner()))
        .expect("réouverture MKV Cluster taille inconnue");
    let p1 = demux.next_packet().expect("1er paquet").expect("paquet 1");
    let p2 = demux.next_packet().expect("2e paquet").expect("paquet 2");
    assert_eq!((p1.pts_us, p2.pts_us), (0, 1_000_000));
    assert_eq!(demux.next_packet().expect("fin de flux"), None);

    // Seek sans Cues : revient au 1er Cluster connu avec discontinuité.
    demux.seek(500_000).expect("seek sur 1er Cluster");
    let after_seek = demux.next_packet().expect("paquet après seek").expect("paquet attendu");
    assert_eq!(after_seek.pts_us, 0);
    assert!(after_seek.discontinuity);

    // Cas B : Cues en tête contenant un CuePoint vérifié (Cluster inconnu) et un CuePoint non vérifiable (2e Cluster).
    let mut cluster2_body = ebml_uint(0xE7, 2000);
    cluster2_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x03])));
    let cluster2 = ebml_elem(0x1F43_B675, &cluster2_body);

    let cues_placeholder = 96usize;
    let c1_rel = (info.len() + tracks.len() + cues_placeholder) as u64;
    let c2_rel = c1_rel + unknown_cluster.len() as u64;

    let mut cp1 = ebml_uint(0xB3, 0);
    let mut ctp1 = ebml_uint(0xF7, 1);
    ctp1.extend_from_slice(&ebml_uint(0xF1, c1_rel));
    cp1.extend_from_slice(&ebml_elem(0xB7, &ctp1));

    let mut cp2 = ebml_uint(0xB3, 2000);
    let mut ctp2 = ebml_uint(0xF7, 1);
    ctp2.extend_from_slice(&ebml_uint(0xF1, c2_rel));
    cp2.extend_from_slice(&ebml_elem(0xB7, &ctp2));

    let mut cues_body = ebml_elem(0xBB, &cp1);
    cues_body.extend_from_slice(&ebml_elem(0xBB, &cp2));
    let mut cues_front = ebml_elem(0x1C53_BB6B, &cues_body);
    let pad2 = cues_placeholder - cues_front.len() - 2;
    cues_front.push(0xEC);
    cues_front.push((pad2 as u8) | 0x80);
    cues_front.resize(cues_placeholder, 0);

    let mut seg2 = Vec::new();
    seg2.extend_from_slice(&info);
    seg2.extend_from_slice(&tracks);
    seg2.extend_from_slice(&cues_front);
    seg2.extend_from_slice(&unknown_cluster);
    let c2_offset_in_seg = seg2.len() as u64;
    seg2.extend_from_slice(&cluster2);

    let hdr2 = ebml_header("matroska");
    let seg2_elem = ebml_elem(0x1853_8067, &seg2);
    let seg2_hdr_len = (seg2_elem.len() - seg2.len()) as u64;
    let c2_abs_start = hdr2.len() as u64 + seg2_hdr_len + c2_offset_in_seg;
    let c2_abs_end = c2_abs_start + cluster2.len() as u64;

    let mut mkv2 = hdr2;
    mkv2.extend_from_slice(&seg2_elem);

    let reader2 = GuardedReader::new(mkv2, c2_abs_start..c2_abs_end);
    let demux2 = MkvDemuxer::open(reader2).expect("MKV avec Cues mixtes vérifié/non vérifiable doit s'ouvrir");
    assert_eq!(demux2.cues_count(), 1, "seul le CuePoint vérifié doit être retenu");
    assert!(!demux2.into_inner().touched_forbidden, "aucune lecture sur le 2e Cluster non vérifiable à l'ouverture");
}

#[test]
fn given_mkv_hevc_and_subtitle_tracks_when_opened_then_video_codec_is_hevc_and_subtitles_carry_their_codec_or_unknown()
{
    let mut info_body = ebml_uint(0x2A_D7B1, 1_000_000);
    info_body.extend_from_slice(&ebml_elem(0x4489, &2000.0f64.to_be_bytes()));
    let info = ebml_elem(0x1549_A966, &info_body);

    let mut video_body = ebml_uint(0xD7, 1);
    video_body.extend_from_slice(&ebml_uint(0x83, 1)); // video
    video_body.extend_from_slice(&ebml_elem(0x86, b"V_MPEGH/ISO/HEVC"));
    video_body.extend_from_slice(&ebml_elem(0x63A2, &[0x01, 0x01, 0x60, 0x00]));
    let mut px = ebml_uint(0xB0, 1920);
    px.extend_from_slice(&ebml_uint(0xBA, 1080));
    video_body.extend_from_slice(&ebml_elem(0xE0, &px));

    let mut pgs_body = ebml_uint(0xD7, 2);
    pgs_body.extend_from_slice(&ebml_uint(0x83, 17)); // subtitle
    pgs_body.extend_from_slice(&ebml_elem(0x86, b"S_HDMV/PGS"));

    let mut unknown_sub_body = ebml_uint(0xD7, 3);
    unknown_sub_body.extend_from_slice(&ebml_uint(0x83, 17)); // subtitle
    unknown_sub_body.extend_from_slice(&ebml_elem(0x86, b"S_ZZ_UNKNOWN"));

    let mut tracks_body = ebml_elem(0xAE, &video_body);
    tracks_body.extend_from_slice(&ebml_elem(0xAE, &pgs_body));
    tracks_body.extend_from_slice(&ebml_elem(0xAE, &unknown_sub_body));
    let tracks = ebml_elem(0x1654_AE6B, &tracks_body);

    let mut cluster_body = ebml_uint(0xE7, 0);
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x26, 0x01])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);

    let mut seg = Vec::new();
    seg.extend_from_slice(&info);
    seg.extend_from_slice(&tracks);
    seg.extend_from_slice(&cluster);

    let mut mkv = ebml_header("matroska");
    mkv.extend_from_slice(&ebml_elem(0x1853_8067, &seg));

    let demux = MkvDemuxer::open(Cursor::new(mkv)).expect("ouverture MKV HEVC + sous-titres");
    let parsed_tracks = demux.tracks();
    assert_eq!(parsed_tracks.len(), 3);
    assert_eq!(parsed_tracks[0].codec, Codec::Hevc);
    assert_eq!(parsed_tracks[1].codec, Codec::Pgs);
    assert_eq!(parsed_tracks[2].codec, Codec::Unknown);
}
