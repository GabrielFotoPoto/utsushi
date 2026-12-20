//! Tests TDD de la lecture des blocs de sous-titres MKV (lot ST.7 : critères 7.1 à 7.4 et 7.6).
//!
//! Les fichiers d'essai sont construits en ligne (données fictives `ZZ-TEST-*`) avec les briques EBML de
//! `corpus_mkv` : le lot ST.21 (`corpus_subtitles.rs`) n'est pas fusionné ; à rebrancher ensuite.

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::time::Duration;

use utsushi_analyze::corpus_mkv::{
    SynthSubtitleTrack, SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_elem_declared_size, ebml_header, ebml_uint,
    make_block_payload, make_header_strip_encoding, make_info, make_subtitle_track_entry, make_video_track_entry,
    reference_mkv_with_attachments_and_ass,
};
use utsushi_analyze::demux::DemuxError;
use utsushi_analyze::demux::mkv::{MkvDemuxer, ScanLimits, SubtitleCodec, SubtitleCompression};

const SRT: u64 = 2;
const ASS: u64 = 3;
const PGS: u64 = 4;
const UNKNOWN: u64 = 5;

fn video_entry() -> Vec<u8> {
    make_video_track_entry(&SynthVideoTrack {
        track_num: 1,
        codec_id: "V_MPEG4/ISO/AVC",
        codec_private: &avcc_high_8_bit(),
        width: 1920,
        height: 1080,
        content_encodings: None,
    })
}

fn sub_entry(num: u64, codec_id: &str, raw: Vec<u8>) -> Vec<u8> {
    make_subtitle_track_entry(&SynthSubtitleTrack {
        track_num: num,
        codec_id,
        language: Some(b"fre"),
        name: Some(b"ZZ-TEST-piste"),
        flag_default: Some(1),
        flag_forced: None,
        flag_hearing_impaired: None,
        raw_flags: raw,
    })
}

fn simple_block(track: u64, rel_ts: i16, data: &[u8]) -> Vec<u8> {
    ebml_elem(0xA3, &make_block_payload(track, rel_ts, 0x80, data))
}

fn block_group(track: u64, rel_ts: i16, duration_ticks: u64, data: &[u8]) -> Vec<u8> {
    let mut body = ebml_elem(0xA1, &make_block_payload(track, rel_ts, 0, data));
    body.extend_from_slice(&ebml_uint(0x9B, duration_ticks));
    ebml_elem(0xA0, &body)
}

fn cluster(timestamp_ms: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut body = ebml_uint(0xE7, timestamp_ms);
    for b in blocks {
        body.extend_from_slice(b);
    }
    ebml_elem(0x1F43_B675, &body)
}

/// Segment : Info, Tracks (vidéo piste 1 + `extra_tracks`), clusters. Chaque cluster commence par une image vidéo.
fn mkv(extra_tracks: &[Vec<u8>], clusters: &[Vec<u8>]) -> Vec<u8> {
    let mut tracks = video_entry();
    for t in extra_tracks {
        tracks.extend_from_slice(t);
    }
    let mut seg = make_info(1_000_000, 8_000.0);
    seg.extend_from_slice(&ebml_elem(0x1654_AE6B, &tracks));
    for c in clusters {
        seg.extend_from_slice(c);
    }
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg));
    out
}

fn video_block() -> Vec<u8> {
    simple_block(1, 0, &[0x65, 0, 0, 0xAA])
}

fn three_tracks() -> Vec<Vec<u8>> {
    let ass_private = ebml_elem(0x63A2, b"[Script Info]\nZZ-TEST");
    vec![
        sub_entry(SRT, "S_TEXT/UTF8", Vec::new()),
        sub_entry(ASS, "S_TEXT/ASS", ass_private),
        sub_entry(PGS, "S_HDMV/PGS", Vec::new()),
        sub_entry(UNKNOWN, "S_ZZ-TEST/INCONNU", Vec::new()),
    ]
}

fn open(bytes: Vec<u8>) -> MkvDemuxer<Cursor<Vec<u8>>> {
    MkvDemuxer::open(Cursor::new(bytes)).unwrap()
}

fn srt_clusters() -> Vec<Vec<u8>> {
    vec![
        cluster(
            1000,
            &[
                video_block(),
                simple_block(SRT, 0, b"ZZ-TEST-un"),
                simple_block(ASS, 0, b"ZZ-TEST-autre-piste"),
                block_group(SRT, 500, 1500, b"ZZ-TEST-deux"),
            ],
        ),
        cluster(5000, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-trois")]),
    ]
}

#[test]
fn st7_1_given_pistes_srt_ass_pgs_inconnue_when_listees_then_codec_langue_titre_drapeaux_et_codec_private() {
    let demux = open(mkv(&three_tracks(), &srt_clusters()));
    let tracks = demux.subtitle_tracks();
    let codecs: Vec<_> = tracks.iter().map(|t| (t.track_number, t.codec)).collect();
    assert_eq!(
        codecs,
        vec![
            (SRT, SubtitleCodec::Srt),
            (ASS, SubtitleCodec::Ass),
            (PGS, SubtitleCodec::Pgs),
            (UNKNOWN, SubtitleCodec::Unknown)
        ]
    );
    assert_eq!(tracks[0].info.language, Some(*b"fre"));
    assert_eq!(tracks[0].info.title.as_str(), "ZZ-TEST-piste");
    assert!(tracks[0].info.default);
    assert!(!tracks[0].info.forced && !tracks[0].info.hearing_impaired);
    assert_eq!(tracks[1].codec_private, b"[Script Info]\nZZ-TEST");
    assert_eq!(tracks[0].compression, SubtitleCompression::None);
}

#[test]
fn st7_1_given_codec_id_connus_when_mappes_then_webvtt_vobsub_et_ssa() {
    let tracks = vec![
        sub_entry(2, "S_TEXT/WEBVTT", Vec::new()),
        sub_entry(3, "S_VOBSUB", Vec::new()),
        sub_entry(4, "S_TEXT/SSA", Vec::new()),
        sub_entry(5, "S_ASS", Vec::new()),
    ];
    let demux = open(mkv(&tracks, &[cluster(0, &[video_block()])]));
    let codecs: Vec<_> = demux.subtitle_tracks().iter().map(|t| t.codec).collect();
    assert_eq!(codecs, vec![SubtitleCodec::WebVtt, SubtitleCodec::VobSub, SubtitleCodec::Ass, SubtitleCodec::Ass]);
}

#[test]
fn st7_2_given_piste_choisie_when_lue_then_debut_duree_octets_dans_l_ordre_sans_les_autres_pistes() {
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert!(!scan.partial);
    let got: Vec<(i64, Option<i64>, &[u8])> =
        scan.blocks.iter().map(|b| (b.start_us, b.duration_us, b.data.as_slice())).collect();
    assert_eq!(
        got,
        vec![
            (1_000_000, None, &b"ZZ-TEST-un"[..]),
            (1_500_000, Some(1_500_000), &b"ZZ-TEST-deux"[..]),
            (5_000_000, None, &b"ZZ-TEST-trois"[..]),
        ]
    );
}

#[test]
fn st7_2_given_lecture_des_blocs_when_terminee_then_la_lecture_video_reste_intacte_et_relisible() {
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    let first = demux.read_subtitle_blocks(SRT).unwrap();
    let again = demux.read_subtitle_blocks(SRT).unwrap();
    assert_eq!(first, again);
    let packet = demux.next_packet().unwrap().unwrap();
    assert_eq!(packet.pts_us, 1_000_000);
    assert_eq!(packet.data, vec![0x65, 0, 0, 0xAA]);
}

#[test]
fn st7_3_given_suppression_d_entete_when_lue_then_octets_reconstitues() {
    let raw = make_header_strip_encoding(b"ZZ-TEST-");
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, b"debut")])];
    let mut demux = open(mkv(&tracks, &clusters));
    assert_eq!(demux.subtitle_tracks()[0].compression, SubtitleCompression::HeaderStrip(b"ZZ-TEST-".to_vec()));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-debut");
}

#[test]
fn st7_3_given_zlib_when_lue_then_refus_sans_decompression_mais_piste_listee() {
    let mut comp = ebml_uint(0x4254, 0); // ContentCompAlgo = zlib
    comp.extend_from_slice(&ebml_elem(0x4255, b"ZZ"));
    let mut enc = ebml_uint(0x5032, 1);
    enc.extend_from_slice(&ebml_uint(0x5033, 0));
    enc.extend_from_slice(&ebml_elem(0x5034, &comp));
    let raw = ebml_elem(0x6D80, &ebml_elem(0x6240, &enc));
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-compresse")])];
    let mut demux = open(mkv(&tracks, &clusters));
    assert_eq!(demux.subtitle_tracks()[0].compression, SubtitleCompression::Unsupported);
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::UnsupportedEncoding));
}

#[test]
fn st7_2_given_piste_inconnue_video_ou_absente_when_lue_then_refus_type() {
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    assert_eq!(demux.read_subtitle_blocks(UNKNOWN), Err(DemuxError::UnsupportedCodec));
    assert_eq!(demux.read_subtitle_blocks(1), Err(DemuxError::UnsupportedCodec));
    assert_eq!(demux.read_subtitle_blocks(99), Err(DemuxError::UnsupportedCodec));
    assert_eq!(demux.read_subtitle_blocks(0), Err(DemuxError::UnsupportedCodec));
}

#[test]
fn st7_4_given_bloc_dont_la_taille_declaree_deborde_when_lue_then_blocs_valides_gardes_et_partiel() {
    let truncated = ebml_elem_declared_size(0xA3, 10_000, &make_block_payload(SRT, 0, 0x80, b"ZZ-TEST-coupe"));
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 100, b"ZZ-TEST-valide"), truncated])];
    let mut demux = open(mkv(&three_tracks(), &clusters));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-valide");
}

#[test]
fn st7_4_given_bloc_de_1_mio_sur_piste_texte_when_lue_then_arret_partiel_et_blocs_precedents_gardes() {
    let huge = vec![b'x'; 1024 * 1024];
    let clusters = vec![
        cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-avant")]),
        cluster(1000, &[video_block(), simple_block(SRT, 0, &huge), simple_block(SRT, 10, b"ZZ-TEST-apres")]),
    ];
    let mut demux = open(mkv(&three_tracks(), &clusters));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-avant");
}

#[test]
fn st7_4_given_bloc_de_1_mio_sur_piste_image_when_lue_then_accepte_mais_un_octet_de_plus_refuse() {
    let exact = vec![0u8; 1024 * 1024];
    let over = vec![0u8; 1024 * 1024 + 1];
    let ok = vec![cluster(0, &[video_block(), simple_block(PGS, 0, &exact)])];
    let scan = open(mkv(&three_tracks(), &ok)).read_subtitle_blocks(PGS).unwrap();
    assert!(!scan.partial);
    assert_eq!(scan.blocks[0].data.len(), 1024 * 1024);
    let bad = vec![cluster(0, &[video_block(), simple_block(PGS, 0, &over)])];
    let scan = open(mkv(&three_tracks(), &bad)).read_subtitle_blocks(PGS).unwrap();
    assert!(scan.partial);
    assert!(scan.blocks.is_empty());
}

#[test]
fn st7_4_given_horodatage_ou_duree_negatif_ou_enorme_when_lue_then_bloc_ecarte_et_partiel() {
    let clusters = vec![
        // Début négatif : horodatage de cluster 0 et décalage -5.
        cluster(0, &[video_block(), simple_block(SRT, -5, b"ZZ-TEST-negatif")]),
        // Durée énorme (10^15 ticks).
        cluster(1000, &[video_block(), block_group(SRT, 0, 1_000_000_000_000_000, b"ZZ-TEST-duree")]),
        // Horodatage de cluster énorme (2^50 ms).
        cluster(1 << 50, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-enorme")]),
        cluster(3000, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-bon")]),
    ];
    let mut demux = open(mkv(&three_tracks(), &clusters));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-bon");
}

#[test]
fn st7_4_given_bloc_de_piste_zero_when_lue_then_arret_partiel_sans_panique() {
    let clusters = vec![cluster(
        0,
        &[
            video_block(),
            simple_block(SRT, 0, b"ZZ-TEST-avant"),
            simple_block(0, 0, b"ZZ-TEST-zero"),
            simple_block(SRT, 5, b"ZZ-TEST-apres"),
        ],
    )];
    let scan = open(mkv(&three_tracks(), &clusters)).read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
}

#[test]
fn st7_4_given_bloc_lace_when_lue_then_bloc_ecarte_et_partiel() {
    let laced = ebml_elem(0xA3, &make_block_payload(SRT, 0, 0x82, b"ZZ-TEST-lace"));
    let clusters = vec![cluster(0, &[video_block(), laced, simple_block(SRT, 5, b"ZZ-TEST-simple")])];
    let scan = open(mkv(&three_tracks(), &clusters)).read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-simple");
}

#[test]
fn st7_4_given_plus_de_50_000_cues_when_lue_then_plafond_et_partiel() {
    let blocks: Vec<Vec<u8>> =
        std::iter::once(video_block()).chain((0..50_001).map(|i| simple_block(SRT, (i % 1000) as i16, b"x"))).collect();
    let mut demux = open(mkv(&three_tracks(), &[cluster(0, &blocks)]));
    let scan = demux
        .read_subtitle_blocks_with(SRT, ScanLimits { max_elements: 10_000_000, max_duration: Duration::from_secs(60) })
        .unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 50_000);
}

#[test]
fn st7_4_given_plafond_d_elements_when_atteint_then_arret_partiel_sans_erreur() {
    let blocks: Vec<Vec<u8>> =
        std::iter::once(video_block()).chain((0..100).map(|i| simple_block(SRT, i, b"x"))).collect();
    let mut demux = open(mkv(&three_tracks(), &[cluster(0, &blocks)]));
    let scan = demux
        .read_subtitle_blocks_with(SRT, ScanLimits { max_elements: 20, max_duration: Duration::from_secs(60) })
        .unwrap();
    assert!(scan.partial);
    assert!(!scan.blocks.is_empty() && scan.blocks.len() < 100);
}

#[test]
fn st7_4_given_plafond_de_temps_nul_when_lue_then_arret_partiel_sans_panique() {
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    let scan = demux
        .read_subtitle_blocks_with(SRT, ScanLimits { max_elements: 1_000_000, max_duration: Duration::ZERO })
        .unwrap();
    assert!(scan.partial);
}

/// Lecteur qui note tout accès à une plage interdite (les pièces jointes, CF2c-3).
struct GuardedReader {
    inner: Cursor<Vec<u8>>,
    forbidden: Range<u64>,
    touched: bool,
}

impl Read for GuardedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let n = self.inner.read(buf)?;
        let end = start + n as u64;
        if n > 0 && start < self.forbidden.end && end > self.forbidden.start {
            self.touched = true;
        }
        Ok(n)
    }
}

impl Seek for GuardedReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn st7_6_given_pieces_jointes_when_les_blocs_sont_lus_then_elles_restent_sautees() {
    let (bytes, forbidden) = reference_mkv_with_attachments_and_ass();
    let mut demux = MkvDemuxer::open(GuardedReader { inner: Cursor::new(bytes), forbidden, touched: false }).unwrap();
    let skipped = demux.attachments_skipped();
    let ass: Vec<u64> =
        demux.subtitle_tracks().iter().filter(|t| t.codec == SubtitleCodec::Ass).map(|t| t.track_number).collect();
    for track in ass {
        let _ = demux.read_subtitle_blocks(track);
    }
    assert_eq!(demux.attachments_skipped(), skipped);
    assert!(!demux.into_inner().touched, "une pièce jointe a été lue");
}

/// Mesure manuelle (7.5) : `UTSUSHI_ST7_FILE=<fichier> cargo test ... -- --ignored --nocapture`. Lecture seule.
#[test]
#[ignore = "mesure manuelle sur un vrai fichier"]
fn st7_5_mesure_du_parcours_complet_d_une_piste_sur_un_fichier_reel() {
    let Ok(path) = std::env::var("UTSUSHI_ST7_FILE") else { return };
    let file = std::fs::File::open(path).unwrap();
    let mut demux = MkvDemuxer::open(io::BufReader::new(file)).unwrap();
    let tracks: Vec<_> = demux.subtitle_tracks().iter().map(|t| (t.track_number, t.codec)).collect();
    for (number, codec) in tracks {
        let started = std::time::Instant::now();
        let limits = ScanLimits { max_elements: u32::MAX, max_duration: Duration::from_secs(600) };
        let scan = demux.read_subtitle_blocks_with(number, limits);
        let elapsed = started.elapsed();
        match scan {
            Ok(scan) => println!(
                "piste {number} {codec:?} : {} blocs, partiel={}, {elapsed:?}",
                scan.blocks.len(),
                scan.partial
            ),
            Err(error) => println!("piste {number} {codec:?} : {error:?}, {elapsed:?}"),
        }
    }
}
