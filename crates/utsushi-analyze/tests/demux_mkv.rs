//! Tests d'intégration du démultiplexeur MKV (sous-lot F.2c : CF2c-1 à CF2c-4).

use std::collections::HashSet;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;

use utsushi_analyze::corpus_mkv::{
    MkvExpected, mkv_samples, reference_mkv_h264, reference_mkv_header_strip, reference_mkv_hevc,
    reference_mkv_with_attachments_and_ass,
};
use utsushi_analyze::demux::DemuxError;
use utsushi_analyze::demux::mkv::MkvDemuxer;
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
fn cf2c_2_given_encodages_interdits_et_lacing_video_when_ouverts_ou_lus_then_refus_propre() {
    let samples = mkv_samples();
    let check_sample = |name: &str, expected_code: ErrorCode| {
        let sample = samples.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} absent"));
        let res = MkvDemuxer::open(Cursor::new(sample.bytes.clone())).and_then(|mut d| {
            while d.next_packet()?.is_some() {}
            Ok(())
        });
        let err = res.expect_err(&format!("{name} aurait dû être refusé"));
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
