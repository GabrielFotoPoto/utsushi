//! Tests TDD de la lecture des blocs de sous-titres MKV (lot ST.7 : critères 7.1 à 7.4 et 7.6).
//!
//! Les fichiers de référence et les cas hostiles communs viennent de ST.21 (`corpus_subtitles.rs`). Les cas propres
//! à ST.7 que ST.21 ne couvre pas (suppression d'en-tête, bloc lacé, plafonds d'éléments, de temps et de cues,
//! bloc d'image de 1 Mio...) sont construits en ligne avec les briques EBML de `corpus_mkv` (données fictives
//! `ZZ-TEST-*`).

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::time::Duration;

use utsushi_analyze::corpus_mkv::{
    SynthAudioTrack, SynthSubtitleTrack, SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_elem_declared_size,
    ebml_header, ebml_uint, make_block_payload, make_header_strip_encoding, make_info, make_subtitle_track_entry,
    make_video_track_entry, reference_mkv_with_attachments_and_ass,
};
use utsushi_analyze::corpus_subtitles::{
    ASS_CODEC_PRIVATE, ASS_SAMPLE, SRT_SAMPLE, SRT_SAMPLE_2, VOBSUB_IDX, mkv_hostile_cases, pgs_display_set,
    reference_mkv_all_subtitles, reference_mkv_compressed, reference_mkv_subtitles,
};
use utsushi_analyze::demux::DemuxError;
use utsushi_analyze::demux::mkv::{MkvDemuxer, ScanLimits, SubtitleCompression};
use utsushi_ipc::Codec;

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
fn st7_1_given_codec_id_connus_when_mappes_then_webvtt_vobsub_et_ssa() {
    let tracks = vec![
        sub_entry(2, "S_TEXT/WEBVTT", Vec::new()),
        sub_entry(3, "S_VOBSUB", Vec::new()),
        sub_entry(4, "S_TEXT/SSA", Vec::new()),
        sub_entry(5, "S_ASS", Vec::new()),
    ];
    let demux = open(mkv(&tracks, &[cluster(0, &[video_block()])]));
    let codecs: Vec<_> = demux.subtitle_tracks().iter().map(|t| t.codec).collect();
    assert_eq!(codecs, vec![Codec::WebVtt, Codec::VobSub, Codec::Ass, Codec::Ass]);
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
fn st7_4_given_bloc_de_1_mio_sur_piste_texte_when_lue_then_limit_exceeded() {
    let huge = vec![b'x'; 1024 * 1024];
    let clusters = vec![
        cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-avant")]),
        cluster(1000, &[video_block(), simple_block(SRT, 0, &huge), simple_block(SRT, 10, b"ZZ-TEST-apres")]),
    ];
    let mut demux = open(mkv(&three_tracks(), &clusters));
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::LimitExceeded));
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
    assert_eq!(open(mkv(&three_tracks(), &bad)).read_subtitle_blocks(PGS), Err(DemuxError::LimitExceeded));
}

#[test]
fn st7_4_given_taille_totale_texte_au_dela_de_8_mio_when_lue_then_limit_exceeded() {
    // 129 blocs de 64 Kio chacun depassent le plafond total de 8 Mio (128 * 64 Kio).
    let chunk = vec![b'a'; 64 * 1024];
    let blocks: Vec<Vec<u8>> =
        std::iter::once(video_block()).chain((0..129).map(|i| simple_block(SRT, i as i16, &chunk))).collect();
    let mut demux = open(mkv(&three_tracks(), &[cluster(0, &blocks)]));
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::LimitExceeded));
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
fn st7_4_given_plus_de_50_000_cues_when_lue_then_limit_exceeded() {
    let blocks: Vec<Vec<u8>> =
        std::iter::once(video_block()).chain((0..50_001).map(|i| simple_block(SRT, (i % 1000) as i16, b"x"))).collect();
    let mut demux = open(mkv(&three_tracks(), &[cluster(0, &blocks)]));
    assert_eq!(
        demux.read_subtitle_blocks_with(
            SRT,
            ScanLimits { max_elements: 10_000_000, max_duration: Duration::from_secs(60) },
        ),
        Err(DemuxError::LimitExceeded)
    );
}

#[test]
fn st7_4_given_plafond_d_elements_when_atteint_then_limit_exceeded() {
    let blocks: Vec<Vec<u8>> =
        std::iter::once(video_block()).chain((0..100).map(|i| simple_block(SRT, i, b"x"))).collect();
    let mut demux = open(mkv(&three_tracks(), &[cluster(0, &blocks)]));
    assert_eq!(
        demux.read_subtitle_blocks_with(SRT, ScanLimits { max_elements: 20, max_duration: Duration::from_secs(60) }),
        Err(DemuxError::LimitExceeded)
    );
}

#[test]
fn st7_4_given_plafond_de_temps_nul_when_lue_then_limit_exceeded() {
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    assert_eq!(
        demux.read_subtitle_blocks_with(SRT, ScanLimits { max_elements: 1_000_000, max_duration: Duration::ZERO }),
        Err(DemuxError::LimitExceeded)
    );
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
        demux.subtitle_tracks().iter().filter(|t| t.codec == Codec::Ass).map(|t| t.track_number).collect();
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

#[test]
fn st7_1_given_fichier_de_reference_when_pistes_listees_then_codec_langue_titre_drapeaux_et_codec_private() {
    let demux = open(reference_mkv_subtitles());
    let tracks = demux.subtitle_tracks();
    let codecs: Vec<_> = tracks.iter().map(|t| (t.track_number, t.codec)).collect();
    assert_eq!(codecs, vec![(2, Codec::Srt), (3, Codec::Ass), (4, Codec::Pgs)]);
    assert_eq!(tracks[0].info.language, Some(*b"fra"));
    assert_eq!(tracks[0].info.title.as_str(), "ZZ-TEST SRT");
    assert!(tracks[0].info.default && tracks[0].info.forced && !tracks[0].info.hearing_impaired);
    assert!(tracks[1].info.hearing_impaired && !tracks[1].info.default);
    assert_eq!(tracks[1].codec_private, ASS_CODEC_PRIVATE);
    assert_eq!(tracks[0].compression, SubtitleCompression::None);
}

#[test]
fn st7_1_given_tous_les_formats_when_pistes_listees_then_webvtt_vobsub_et_inconnu() {
    let demux = open(reference_mkv_all_subtitles());
    let tracks = demux.subtitle_tracks();
    let codecs: Vec<_> = tracks.iter().map(|t| t.codec).collect();
    assert_eq!(codecs, vec![Codec::Srt, Codec::Ass, Codec::Pgs, Codec::VobSub, Codec::WebVtt, Codec::Unknown]);
    assert_eq!(tracks[3].codec_private, VOBSUB_IDX);
}

#[test]
fn st7_2_given_piste_choisie_when_lue_then_debut_duree_octets_dans_l_ordre_sans_les_autres_pistes() {
    let mut demux = open(reference_mkv_subtitles());
    let scan = demux.read_subtitle_blocks(2).unwrap();
    assert!(!scan.partial);
    let got: Vec<(i64, Option<i64>, &[u8])> =
        scan.blocks.iter().map(|b| (b.start_us, b.duration_us, b.data.as_slice())).collect();
    assert_eq!(
        got,
        vec![(1_000_000, None, SRT_SAMPLE), (4_000_000, Some(2_000_000), SRT_SAMPLE_2)],
        "SimpleBlock sans durée, BlockGroup avec BlockDuration"
    );
    let ass = demux.read_subtitle_blocks(3).unwrap();
    assert_eq!(ass.blocks.len(), 1);
    assert_eq!((ass.blocks[0].start_us, ass.blocks[0].data.as_slice()), (1_500_000, ASS_SAMPLE));
    let pgs = demux.read_subtitle_blocks(4).unwrap();
    assert_eq!((pgs.blocks[0].start_us, pgs.blocks[0].data.as_slice()), (6_000_000, pgs_display_set().as_slice()));
}

#[test]
fn st7_2_given_lecture_des_blocs_when_terminee_then_la_lecture_video_reste_intacte_et_relisible() {
    let mut demux = open(reference_mkv_subtitles());
    let first = demux.read_subtitle_blocks(2).unwrap();
    assert_eq!(first, demux.read_subtitle_blocks(2).unwrap());
    let packet = demux.next_packet().unwrap().unwrap();
    assert_eq!(packet.pts_us, 0);
    assert_eq!(packet.data, vec![0x65, 0x88, 0x84, 0x21]);
}

#[test]
fn st7_2_given_piste_inconnue_video_ou_absente_when_lue_then_refus_type() {
    let mut demux = open(reference_mkv_all_subtitles());
    for track in [7, 1, 99, 0] {
        assert_eq!(demux.read_subtitle_blocks(track), Err(DemuxError::UnsupportedCodec), "piste {track}");
    }
}

#[test]
fn st7_3_given_zlib_when_lue_then_refus_sans_decompression_mais_piste_listee() {
    let mut demux = open(reference_mkv_compressed());
    assert_eq!(demux.subtitle_tracks()[0].compression, SubtitleCompression::Unsupported);
    assert_eq!(demux.read_subtitle_blocks(2), Err(DemuxError::UnsupportedEncoding));
}

#[test]
fn st7_4_given_cas_hostiles_de_st21_when_lus_then_refus_ou_lecture_partielle_sans_panique() {
    for (name, file) in mkv_hostile_cases() {
        match MkvDemuxer::open(Cursor::new(file)) {
            // Structure refusée dès l'ouverture : piste 0, fichier coupé dans un cluster, taille de cluster déclarée démesurée.
            Err(error) => {
                assert!(
                    matches!(name, "ZZ-TEST-tronque-milieu-bloc.mkv" | "ZZ-TEST-piste-0.mkv" | "ZZ-TEST-10m-blocs.mkv"),
                    "{name} : ouverture refusée ({error:?})"
                );
                assert_eq!(error, DemuxError::MalformedData, "{name}");
            }
            Ok(mut demux) => match name {
                "ZZ-TEST-compresse.mkv" => {
                    assert_eq!(demux.read_subtitle_blocks(2), Err(DemuxError::UnsupportedEncoding))
                }
                "ZZ-TEST-bloc-1mio.mkv" => {
                    assert_eq!(demux.read_subtitle_blocks(2), Err(DemuxError::LimitExceeded), "{name}");
                }
                "ZZ-TEST-duree-horodatage-hostiles.mkv" => {
                    let scan = demux.read_subtitle_blocks(2).unwrap();
                    assert!(scan.partial && scan.blocks.is_empty(), "{name}");
                }
                other => panic!("cas hostile inattendu : {other}"),
            },
        }
    }
}

fn audio_entry(num: u64) -> Vec<u8> {
    utsushi_analyze::corpus_mkv::make_audio_track_entry(&SynthAudioTrack {
        track_num: num,
        codec_id: "A_AAC",
        language: Some(b"fre"),
        name: None,
        flag_default: None,
        channels: Some(2),
        sampling_frequency: Some(48_000.0),
    })
}

#[test]
fn st7_1_given_piste_de_sous_titres_when_sondee_ou_ouverte_then_track_info_porte_le_codec_du_contrat() {
    let bytes = reference_mkv_all_subtitles();
    let demux = open(bytes.clone());
    let codecs: Vec<Codec> =
        demux.tracks().iter().filter(|t| t.kind == utsushi_ipc::TrackKind::Subtitle).map(|t| t.codec).collect();
    assert_eq!(codecs, vec![Codec::Srt, Codec::Ass, Codec::Pgs, Codec::VobSub, Codec::WebVtt, Codec::Unknown]);
    let probed = utsushi_analyze::probe(Cursor::new(bytes)).unwrap();
    let probed: Vec<Codec> =
        probed.tracks.iter().filter(|t| t.kind == utsushi_ipc::TrackKind::Subtitle).map(|t| t.codec).collect();
    assert_eq!(probed, codecs, "la sonde renvoie le même codec");
}

#[test]
fn st7_2_given_numero_de_piste_partage_avec_audio_ou_video_when_lue_then_piste_listee_mais_refusee() {
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-piste-ambigue")])];
    // Une piste audio qui porte le numéro d'une piste SRT.
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", Vec::new()), audio_entry(SRT)];
    let mut demux = open(mkv(&tracks, &clusters));
    assert!(demux.subtitle_tracks()[0].ambiguous);
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::MalformedData));
    // Une piste de sous-titres qui reprend le numéro de la vidéo (1).
    let tracks = vec![sub_entry(1, "S_TEXT/UTF8", Vec::new())];
    let mut demux = open(mkv(&tracks, &[cluster(0, &[video_block()])]));
    assert_eq!(demux.read_subtitle_blocks(1), Err(DemuxError::MalformedData));
    // Deux pistes de sous-titres de même numéro.
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", Vec::new()), sub_entry(SRT, "S_HDMV/PGS", Vec::new())];
    let mut demux = open(mkv(&tracks, &[cluster(0, &[video_block()])]));
    assert!(demux.subtitle_tracks().iter().all(|t| t.ambiguous));
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::MalformedData));
    // Les pistes aux numéros uniques restent lisibles.
    let mut demux = open(mkv(&three_tracks(), &srt_clusters()));
    assert!(demux.subtitle_tracks().iter().all(|t| !t.ambiguous));
    assert!(demux.read_subtitle_blocks(SRT).is_ok());
}

#[test]
fn st7_2_given_numero_de_piste_de_sous_titres_hors_u32_when_lue_then_piste_listee_mais_refusee() {
    let big = u64::from(u32::MAX) + 1;
    let tracks = vec![sub_entry(big, "S_TEXT/UTF8", Vec::new())];
    let mut demux = open(mkv(&tracks, &[cluster(0, &[video_block(), simple_block(big, 0, b"ZZ-TEST-x")])]));
    assert!(demux.subtitle_tracks()[0].ambiguous);
    assert_eq!(demux.read_subtitle_blocks(big), Err(DemuxError::MalformedData));
    let tracks = vec![sub_entry(u64::from(u32::MAX), "S_TEXT/UTF8", Vec::new())];
    let demux = open(mkv(&tracks, &[cluster(0, &[video_block()])]));
    assert!(!demux.subtitle_tracks()[0].ambiguous);
}

#[test]
fn st7_c29_given_pistes_et_blocs_when_formates_en_debug_then_aucun_octet_du_fichier() {
    let secret = b"ZZ-TEST-SECRET-A-NE-JAMAIS-IMPRIMER";
    let raw = [ebml_elem(0x63A2, secret), make_header_strip_encoding(secret)].concat();
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, secret)])];
    let mut demux = open(mkv(&tracks, &clusters));
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    let shown = format!(
        "{:?} {:?} {:?} {:?}",
        demux.subtitle_tracks(),
        scan,
        scan.blocks,
        demux.subtitle_tracks()[0].compression
    );
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(!shown.contains("ZZ-TEST-piste"), "le titre de la piste non plus : {shown}");
    assert!(shown.contains("data_len"), "{shown}");
}

#[test]
fn st7_4_given_deux_content_encodings_dans_une_piste_when_ouverte_then_piste_non_prise_en_charge() {
    let raw = [make_header_strip_encoding(b"AA"), make_header_strip_encoding(b"BB")].concat();
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-x")])];
    let mut demux = open(mkv(&tracks, &clusters));
    assert_eq!(demux.subtitle_tracks()[0].compression, SubtitleCompression::Unsupported);
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::UnsupportedEncoding));
}

/// Lecteur qui échoue (erreur d'entrée-sortie) dès qu'une lecture touche la plage donnée.
struct FailingReader {
    inner: Cursor<Vec<u8>>,
    poisoned: Range<u64>,
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let end = start + buf.len() as u64;
        if start < self.poisoned.end && end > self.poisoned.start {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "ZZ-TEST"));
        }
        self.inner.read(buf)
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> u64 {
    haystack.windows(needle.len()).position(|w| w == needle).unwrap() as u64
}

#[test]
fn st7_4_given_erreur_d_entree_sortie_dans_content_encodings_when_ouvert_then_l_erreur_remonte() {
    let raw = make_header_strip_encoding(b"ZZ-TEST-ES");
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let bytes = mkv(&tracks, &[cluster(0, &[video_block()])]);
    let at = find(&bytes, b"ZZ-TEST-ES");
    let reader = FailingReader { inner: Cursor::new(bytes), poisoned: at..at + 10 };
    assert!(matches!(MkvDemuxer::open(reader).err(), Some(DemuxError::Io(_))));
}

#[test]
fn st7_4_given_bloc_sans_minutage_valide_when_lu_then_sa_charge_n_est_jamais_lue() {
    let marker = b"ZZ-TEST-NE-PAS-LIRE";
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, -5, marker)])];
    let bytes = mkv(&three_tracks(), &clusters);
    let at = find(&bytes, marker);
    let mut demux = MkvDemuxer::open(GuardedReader {
        inner: Cursor::new(bytes),
        forbidden: at..at + marker.len() as u64,
        touched: false,
    })
    .unwrap();
    let scan = demux.read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial && scan.blocks.is_empty());
    assert!(!demux.into_inner().touched, "la charge d'un bloc écarté a été lue");
}

#[test]
fn st7_2_given_doublon_track_number_dans_une_meme_entree_sous_titres_when_lue_then_ambigue_et_refusee() {
    // Deux TrackNumber (2 puis 3, ou 2 puis 2) dans la meme TrackEntry de sous-titres.
    for second in [3u64, 2u64] {
        let entry = sub_entry(2, "S_TEXT/UTF8", ebml_uint(0xD7, second));
        let clusters = vec![cluster(0, &[video_block(), simple_block(second, 0, b"ZZ-TEST-doublon")])];
        let mut demux = open(mkv(&[entry], &clusters));
        assert_eq!(demux.subtitle_tracks().len(), 1);
        assert!(demux.subtitle_tracks()[0].ambiguous, "second={second}");
        assert_eq!(demux.read_subtitle_blocks(second), Err(DemuxError::MalformedData), "second={second}");
        // La lecture video du fichier reste intacte.
        let packet = demux.next_packet().unwrap().unwrap();
        assert_eq!(packet.data, vec![0x65, 0, 0, 0xAA]);
    }
}

#[test]
fn st7_4_given_debut_et_duree_valides_mais_somme_hors_bornes_when_lue_then_bloc_ecarte() {
    // 604 799 000 ms (7 jours moins une seconde) + 5 s de durée dépasse la borne du contrat.
    let clusters = vec![
        cluster(604_799_000, &[video_block(), block_group(SRT, 0, 5000, b"ZZ-TEST-trop-loin")]),
        cluster(1000, &[video_block(), block_group(SRT, 0, 500, b"ZZ-TEST-bon")]),
    ];
    let scan = open(mkv(&three_tracks(), &clusters)).read_subtitle_blocks(SRT).unwrap();
    assert!(scan.partial);
    assert_eq!(scan.blocks.len(), 1);
    assert_eq!(scan.blocks[0].data, b"ZZ-TEST-bon");
}

#[test]
fn st7_4_given_header_strip_trop_grand_sur_sous_titres_when_lue_then_header_strip_too_large() {
    let raw = make_header_strip_encoding(&[b'Z'; 65]);
    let tracks = vec![sub_entry(SRT, "S_TEXT/UTF8", raw)];
    let clusters = vec![cluster(0, &[video_block(), simple_block(SRT, 0, b"ZZ-TEST-strip")])];
    let mut demux = open(mkv(&tracks, &clusters));
    assert_eq!(demux.read_subtitle_blocks(SRT), Err(DemuxError::HeaderStripTooLarge));
    // La lecture video du fichier reste intacte.
    let packet = demux.next_packet().unwrap().unwrap();
    assert_eq!(packet.data, vec![0x65, 0, 0, 0xAA]);
}
