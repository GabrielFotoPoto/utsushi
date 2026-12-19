//! Tests d'acceptation du sous-lot F.2d.1 (CF2d.1-1 et CF2d.1-2) :
//! - sonde MKV complète (`ProbeInfo` avec `video`, `duration_ms`, `tracks`) ;
//! - mode démultiplexage continu MOV et MKV sur le canal de paquets v1 (`StreamInit`, `VideoPacket`,
//!   `Eos`, `Cancel`) avec contre-pression `Credit` (<= 64 trames / <= 32 Mio) et `Seek` à 5 s ;
//! - fichiers hostiles (`ZZ-TEST-hostile.mkv`, `ZZ-TEST-frag.mov`) et confinement AppContainer `utsushi.analyze`.
//!
//! Données fictives uniquement (`ZZ-TEST-*`).

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use utsushi_analyze::corpus_mkv::{
    SynthVideoTrack, avcc_high_8_bit, ebml_elem, ebml_elem_declared_size, ebml_header, ebml_uint, make_block_payload,
    make_info, make_video_track_entry, reference_mkv_h264, reference_mkv_hevc, reference_mkv_with_attachments_and_ass,
};
use utsushi_analyze::corpus_mov::{fragmented_mov_moof, reference_mov_h264, reference_mov_hevc};
use utsushi_analyze::{DemuxStreamConfig, ProbeError, probe, serve_demux_stdio, serve_demux_stream};
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketMessage, PacketSession, read_packet_message,
    write_packet_message,
};
use utsushi_ipc::{Codec, Container, ErrorCode, Message, Role, SeekMode, TrackKind, read_message, write_message};

const WAIT: Duration = Duration::from_secs(10);

/// Construit un MKV hostile dont le premier bloc vidéo est normal mais le deuxième bloc utilise du lacing vidéo.
fn hostile_mkv_mid_stream_lacing() -> Vec<u8> {
    let avcc = utsushi_analyze::corpus_mkv::avcc_high_8_bit();
    let info = make_info(1_000_000, 4_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &avcc,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }),
    );
    let mut cbody = Vec::new();
    cbody.extend_from_slice(&ebml_uint(0xE7, 0));
    // Bloc 1 : image clé valide sans lacing.
    cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01, 0x02, 0x03])));
    // Bloc 2 : lacing Xiph (bits 1..2 = 0x02) sur piste vidéo -> doit être refusé en cours de flux.
    cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 40, 0x02, &[0x01, 0x02, 0x41, 0x01, 0x41, 0x02])));
    let cluster = ebml_elem(0x1F43_B675, &cbody);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&cluster);

    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

/// Construit un MKV hostile avec une taille d'élément EBML falsifiée (10 Gio).
fn hostile_mkv_forged_ebml_size() -> Vec<u8> {
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem_declared_size(0x1853_8067, 10 * 1024 * 1024 * 1024, &[0u8; 16]));
    out
}

/// Construit un MKV hostile avec un `Cluster` de taille inconnue suivi de données.
fn hostile_mkv_unknown_cluster_with_trailing_data() -> Vec<u8> {
    let mut seg_body = Vec::new();
    // Cluster (0x1F43B675) de taille inconnue (0xFF) suivi de données dans le Segment.
    seg_body.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0xFF, 0xE7, 0x81, 0x00]);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

/// Construit un MKV valide avec `num_frames` images clés de `frame_size` octets (une par seconde).
fn synthetic_mkv_with_frames(num_frames: usize, frame_size: usize) -> Vec<u8> {
    let avcc = utsushi_analyze::corpus_mkv::avcc_high_8_bit();
    let duration_ms = (num_frames as f64) * 1_000.0;
    let info = make_info(1_000_000, duration_ms);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &avcc,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }),
    );

    let mut payload = vec![0x41u8; frame_size.max(4)];
    payload[0] = 0x00;
    payload[1] = 0x00;
    payload[2] = 0x00;
    payload[3] = 0x65;

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    for i in 0..num_frames {
        let mut cbody = Vec::new();
        cbody.extend_from_slice(&ebml_uint(0xE7, (i as u64) * 1_000));
        cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &payload)));
        seg_body.extend_from_slice(&ebml_elem(0x1F43_B675, &cbody));
    }

    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

/// Construit un MKV avec un `CodecPrivate` de 64 Kio (<= MAX_CODEC_PRIVATE_BYTES) qui fait
/// dépasser le budget cumulé `MAX_BYTES_READ` (64 Kio) de la sonde.
fn hostile_mkv_codec_private_exceeds_probe_read_budget() -> Vec<u8> {
    let codec_private = vec![0x67u8; 64 * 1024];
    let info = make_info(1_000_000, 4_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &codec_private,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }),
    );
    let mut cbody = Vec::new();
    cbody.extend_from_slice(&ebml_uint(0xE7, 0));
    cbody.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0x01, 0x02, 0x03])));
    let cluster = ebml_elem(0x1F43_B675, &cbody);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&cluster);

    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &seg_body));
    out
}

// --- CF2d.1-1 : Sonde MKV complète ------------------------------------------------------------------

#[test]
fn cf2d1_1_probe_mkv_h264_and_hevc_returns_complete_probe_info() {
    for (name, bytes, expected_codec) in [
        ("ZZ-TEST-1080p.mkv", reference_mkv_h264(), Codec::H264),
        ("ZZ-TEST-1080p-hevc.mkv", reference_mkv_hevc(), Codec::Hevc),
    ] {
        let info = probe(Cursor::new(bytes)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(info.container, Container::Mkv, "{name}");
        assert_eq!(info.duration_ms, 8_000, "{name}");
        let video = info.video.as_ref().expect("video info presente pour MKV");
        assert_eq!(video.codec, expected_codec, "{name}");
        assert_eq!(video.width, 1920, "{name}");
        assert_eq!(video.height, 1080, "{name}");
        assert!(!info.tracks.is_empty(), "{name}: pistes renseignees");
        assert_eq!(info.tracks[0].kind, TrackKind::Video, "{name}");
        Message::Probe(info).validate().expect("ProbeInfo valide au contrat IPC");
    }

    // MKV multi-pistes (vidéo H.264 + sous-titres ASS) : les 2 pistes apparaissent dans `tracks`.
    let (mkv_multi, _) = reference_mkv_with_attachments_and_ass();
    let info = probe(Cursor::new(mkv_multi)).expect("probe MKV multi-pistes");
    assert_eq!(info.container, Container::Mkv);
    assert_eq!(info.tracks.len(), 2);
    assert_eq!(info.tracks[0].kind, TrackKind::Video);
    assert_eq!(info.tracks[1].kind, TrackKind::Subtitle);
}

#[test]
fn cf2d1_2_probe_mkv_codec_private_respects_cumulative_read_budget() {
    let bytes = hostile_mkv_codec_private_exceeds_probe_read_budget();
    let err = probe(Cursor::new(bytes))
        .expect_err("CodecPrivate de 64 Kio + en-tetes EBML doit depasser le budget cumule MAX_BYTES_READ");
    assert_eq!(err, ProbeError::ReadBudgetExceeded);
}

/// MKV à plusieurs pistes vidéo (une par `CodecPrivate` fourni), avec des éléments arbitraires avant et après
/// le premier Cluster.
fn mkv_with_video_tracks_and_parts(codec_privates: &[Vec<u8>], before_cluster: &[u8], after_cluster: &[u8]) -> Vec<u8> {
    let info = make_info(1_000_000, 4_000.0);
    let mut tracks_body = Vec::new();
    for (i, codec_private) in codec_privates.iter().enumerate() {
        tracks_body.extend_from_slice(&make_video_track_entry(&SynthVideoTrack {
            track_num: i as u64 + 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }));
    }
    let tracks = ebml_elem(0x1654_AE6B, &tracks_body);
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_uint(0xE7, 0));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);
    let mut segment_body = Vec::new();
    segment_body.extend_from_slice(&info);
    segment_body.extend_from_slice(&tracks);
    segment_body.extend_from_slice(before_cluster);
    segment_body.extend_from_slice(&cluster);
    segment_body.extend_from_slice(after_cluster);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &segment_body));
    out
}

#[test]
fn given_un_faux_cues_apres_un_cluster_ou_un_cues_avec_un_seul_void_when_on_sonde_then_pas_d_exemption() {
    let codec_private = vec![0x67u8; 64 * 1024];
    let fake_cues = ebml_elem(0x1C53_BB6B, &ebml_elem(0xEC, &vec![0u8; 8_192]));
    let empty: &[u8] = &[];
    for (before, after) in [(empty, fake_cues.as_slice()), (fake_cues.as_slice(), empty)] {
        let bytes = mkv_with_video_tracks_and_parts(std::slice::from_ref(&codec_private), before, after);
        assert_eq!(probe(Cursor::new(bytes)).unwrap_err(), ProbeError::ReadBudgetExceeded);
    }
}

/// MKV valide avec `codec_private_count` pistes vidéo à `CodecPrivate` de 64 Kio et de vrais `Cues` avant le
/// premier Cluster.
fn mkv_with_many_codec_private_and_real_cues(codec_private_count: usize, cue_points: usize) -> Vec<u8> {
    let info = make_info(1_000_000, 4_000.0);
    let codec_private = vec![0x67u8; 64 * 1024];
    let mut tracks_body = Vec::new();
    for i in 0..codec_private_count {
        tracks_body.extend_from_slice(&make_video_track_entry(&SynthVideoTrack {
            track_num: i as u64 + 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &codec_private,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }));
    }
    let tracks = ebml_elem(0x1654_AE6B, &tracks_body);
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_uint(0xE7, 0));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);
    let base = (info.len() + tracks.len()) as u64;
    let mut first_cluster_pos = base;
    let cues = loop {
        let mut track_positions = Vec::new();
        track_positions.extend_from_slice(&ebml_uint(0xF7, 1));
        track_positions.extend_from_slice(&ebml_uint(0xF1, first_cluster_pos));
        let mut cue_body = Vec::new();
        cue_body.extend_from_slice(&ebml_uint(0xB3, 0));
        cue_body.extend_from_slice(&ebml_elem(0xB7, &track_positions));
        let cue_point = ebml_elem(0xBB, &cue_body);
        let mut cues_body = Vec::new();
        for _ in 0..cue_points {
            cues_body.extend_from_slice(&cue_point);
        }
        let cues = ebml_elem(0x1C53_BB6B, &cues_body);
        let pos = base + cues.len() as u64;
        if pos == first_cluster_pos {
            break cues;
        }
        first_cluster_pos = pos;
    };
    let mut segment_body = Vec::new();
    segment_body.extend_from_slice(&info);
    segment_body.extend_from_slice(&tracks);
    segment_body.extend_from_slice(&cues);
    segment_body.extend_from_slice(&cluster);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &segment_body));
    out
}

#[test]
fn given_de_nombreux_codec_private_et_de_vrais_cues_when_on_sonde_then_refus_read_budget_inchange() {
    let bytes = mkv_with_many_codec_private_and_real_cues(8, 100);
    assert_eq!(probe(Cursor::new(bytes)).unwrap_err(), ProbeError::ReadBudgetExceeded);
}

#[test]
fn given_un_cues_imbrique_a_une_profondeur_anormale_when_on_sonde_then_il_est_ignore() {
    let avcc = avcc_high_8_bit();
    let info = make_info(1_000_000, 8_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &avcc,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }),
    );
    let nested_cues = ebml_elem(0x1C53_BB6B, &[0x00]);
    let tags = ebml_elem(0x1254_C367, &nested_cues);
    let mut cluster_body = Vec::new();
    cluster_body.extend_from_slice(&ebml_uint(0xE7, 0));
    cluster_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0])));
    let cluster = ebml_elem(0x1F43_B675, &cluster_body);
    let mut segment_body = Vec::new();
    segment_body.extend_from_slice(&info);
    segment_body.extend_from_slice(&tracks);
    segment_body.extend_from_slice(&tags);
    segment_body.extend_from_slice(&cluster);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &segment_body));
    let info = probe(Cursor::new(out)).expect("Cues imbriqué ignoré");
    assert_eq!(info.container, Container::Mkv);
    assert_eq!(info.video.as_ref().map(|v| (v.codec, v.width, v.height)), Some((Codec::H264, 1920, 1080)));
}

/// MKV valide avec beaucoup de clusters et un index `Cues` volumineux (structure d'un long métrage) :
/// l'index est borné par `MAX_INDEX_BYTES`/`MAX_INDEX_ENTRIES`, pas par `MAX_BYTES_READ`.
fn mkv_with_many_clusters_and_large_cues(clusters: usize, cue_points: usize) -> Vec<u8> {
    let avcc = avcc_high_8_bit();
    let info = make_info(1_000_000, 8_000.0);
    let tracks = ebml_elem(
        0x1654_AE6B,
        &make_video_track_entry(&SynthVideoTrack {
            track_num: 1,
            codec_id: "V_MPEG4/ISO/AVC",
            codec_private: &avcc,
            width: 1920,
            height: 1080,
            content_encodings: None,
        }),
    );
    let mut first_body = Vec::new();
    first_body.extend_from_slice(&ebml_uint(0xE7, 0));
    first_body.extend_from_slice(&ebml_elem(0xA3, &make_block_payload(1, 0, 0x80, &[0x65, 0, 0, 0])));
    let first_cluster = ebml_elem(0x1F43_B675, &first_body);
    let empty_cluster = ebml_elem(0x1F43_B675, &[]);
    let mut clusters_bytes = first_cluster;
    for _ in 1..clusters {
        clusters_bytes.extend_from_slice(&empty_cluster);
    }
    // Cues avant le premier Cluster (et référencé par SeekHead dans le fichier réel) : sa position
    // se calcule en boucle car la longueur de l'index dépend de la taille encodée de cette position.
    let base = (info.len() + tracks.len()) as u64;
    let mut first_cluster_pos = base;
    let cues = loop {
        let mut track_positions = Vec::new();
        track_positions.extend_from_slice(&ebml_uint(0xF7, 1));
        track_positions.extend_from_slice(&ebml_uint(0xF1, first_cluster_pos));
        let mut cue_body = Vec::new();
        cue_body.extend_from_slice(&ebml_uint(0xB3, 0));
        cue_body.extend_from_slice(&ebml_elem(0xB7, &track_positions));
        let cue_point = ebml_elem(0xBB, &cue_body);
        let mut cues_body = Vec::new();
        for _ in 0..cue_points {
            cues_body.extend_from_slice(&cue_point);
        }
        let cues = ebml_elem(0x1C53_BB6B, &cues_body);
        let pos = base + cues.len() as u64;
        if pos == first_cluster_pos {
            break cues;
        }
        first_cluster_pos = pos;
    };
    let mut segment_body = Vec::new();
    segment_body.extend_from_slice(&info);
    segment_body.extend_from_slice(&tracks);
    segment_body.extend_from_slice(&cues);
    segment_body.extend_from_slice(&clusters_bytes);
    let mut out = ebml_header("matroska");
    out.extend_from_slice(&ebml_elem(0x1853_8067, &segment_body));
    out
}

#[test]
fn given_un_mkv_valide_avec_cues_et_nombreux_clusters_when_on_sonde_then_accepte_hors_budget_cues() {
    let bytes = mkv_with_many_clusters_and_large_cues(3_500, 3_500);
    let info = probe(Cursor::new(bytes)).expect("MKV valide : l'index Cues n'est pas compté dans MAX_BYTES_READ");
    assert_eq!(info.container, Container::Mkv);
    assert_eq!(info.duration_ms, 8_000);
    let video = info.video.as_ref().expect("vidéo décrite");
    assert_eq!((video.codec, video.width, video.height), (Codec::H264, 1920, 1080));
    assert_eq!(info.tracks.len(), 1);
    assert_eq!(info.tracks[0].kind, TrackKind::Video);
    Message::Probe(info).validate().expect("ProbeInfo valide au contrat IPC");
}

// --- CF2d.1-1 : Démultiplexage continu MOV et MKV sur le canal de paquets v1 ------------------------

fn run_continuous_demux_and_seek(
    name: &str,
    file_bytes: Vec<u8>,
    expected_container: Container,
    expected_codec: Codec,
) {
    let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
    let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
    let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
    let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

    let handle = thread::spawn(move || {
        serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
            Ok(Cursor::new(file_bytes))
        })
    });

    // Poignée de main contrôle v3 + Open.
    write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello main");
    ctrl_in_w.flush().expect("flush");
    assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));

    write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 42, start_us: 0 }).expect("Open");
    ctrl_in_w.flush().expect("flush");
    let probe_msg = read_message(&mut ctrl_out_r).expect("Probe").expect("Some Probe");
    let Message::Probe(info) = probe_msg else {
        panic!("{name}: attendu Probe, recu {probe_msg:?}");
    };
    assert_eq!(info.container, expected_container, "{name}");
    assert_eq!(info.video.as_ref().map(|v| v.codec), Some(expected_codec), "{name}");
    assert!(info.duration_ms >= 8_000, "{name}: duree {}", info.duration_ms);

    // Lecture du canal de paquets v1 : époque 1 jusqu'à Eos, en rendant des crédits.
    let mut session = PacketSession::new();
    let hello = read_packet_message(&mut pkt_out_r).expect("pkt hello").expect("Some hello");
    session.receive(&hello).expect("session hello");
    assert_eq!(hello, PacketMessage::Hello { role: Role::Analyze }, "{name}");

    let init1 = read_packet_message(&mut pkt_out_r).expect("StreamInit 1").expect("Some init1");
    session.receive(&init1).expect("session init1");
    let init1_bytes = init1.queued_bytes();
    assert!(
        matches!(&init1, PacketMessage::StreamInit(s) if s.epoch == 1 && s.codec == expected_codec && s.width == 1920 && s.height == 1080),
        "{name}: {init1:?}"
    );
    // Rend le crédit de Hello + StreamInit.
    write_packet_message(
        &mut pkt_in_w,
        &PacketMessage::Credit { epoch: 1, packets: 2, bytes: init1_bytes.max(1) as u32 },
    )
    .expect("credit init1");
    pkt_in_w.flush().expect("flush credit");

    let mut epoch1_packets = 0usize;
    loop {
        let msg = read_packet_message(&mut pkt_out_r).expect("pkt epoch1").expect("Some pkt");
        session.receive(&msg).expect("session epoch1");
        let bytes = msg.queued_bytes();
        match msg {
            PacketMessage::VideoPacket(pkt) => {
                assert_eq!(pkt.epoch, 1, "{name}");
                epoch1_packets += 1;
                write_packet_message(
                    &mut pkt_in_w,
                    &PacketMessage::Credit { epoch: 1, packets: 1, bytes: bytes.max(1) as u32 },
                )
                .expect("credit pkt");
                pkt_in_w.flush().expect("flush credit");
            }
            PacketMessage::Eos { epoch } => {
                assert_eq!(epoch, 1, "{name}");
                write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 1, packets: 1, bytes: 1 })
                    .expect("credit eos");
                pkt_in_w.flush().expect("flush credit");
                break;
            }
            other => panic!("{name}: message inattendu en epoque 1: {other:?}"),
        }
    }
    assert!(epoch1_packets >= 12, "{name}: attendu >= 12 paquets en epoque 1, eu {epoch1_packets}");

    // Seek à 5 s -> époque 2. Les crédits sont remis à zéro au Seek : on accorde une fenêtre pour l'époque 2.
    write_message(&mut ctrl_in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 })
        .expect("Seek 5s");
    ctrl_in_w.flush().expect("flush seek");
    write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 2, packets: 8, bytes: 1024 * 1024 })
        .expect("credit initial epoch 2");
    pkt_in_w.flush().expect("flush credit epoch 2");

    let init2 = read_packet_message(&mut pkt_out_r).expect("StreamInit 2").expect("Some init2");
    session.receive(&init2).expect("session init2");
    let init2_bytes = init2.queued_bytes();
    assert!(matches!(&init2, PacketMessage::StreamInit(s) if s.epoch == 2), "{name}: {init2:?}");
    write_packet_message(
        &mut pkt_in_w,
        &PacketMessage::Credit { epoch: 2, packets: 1, bytes: init2_bytes.max(1) as u32 },
    )
    .expect("credit init2");
    pkt_in_w.flush().expect("flush credit");

    let mut epoch2_packets = 0usize;
    loop {
        let msg = read_packet_message(&mut pkt_out_r).expect("pkt epoch2").expect("Some pkt");
        session.receive(&msg).expect("session epoch2");
        let bytes = msg.queued_bytes();
        match msg {
            PacketMessage::VideoPacket(pkt) => {
                assert_eq!(pkt.epoch, 2, "{name}");
                if epoch2_packets == 0 {
                    assert!(pkt.discontinuity, "{name}: premier paquet apres Seek doit avoir discontinuity=true");
                    assert!(pkt.is_keyframe, "{name}: premier paquet apres Seek doit avoir is_keyframe=true");
                    assert!(pkt.pts_us <= 5_000_000, "{name}: keyframe <= 5s, eu {}", pkt.pts_us);
                }
                epoch2_packets += 1;
                write_packet_message(
                    &mut pkt_in_w,
                    &PacketMessage::Credit { epoch: 2, packets: 1, bytes: bytes.max(1) as u32 },
                )
                .expect("credit pkt2");
                pkt_in_w.flush().expect("flush credit");
            }
            PacketMessage::Eos { epoch } => {
                assert_eq!(epoch, 2, "{name}");
                break;
            }
            other => panic!("{name}: message inattendu en epoque 2: {other:?}"),
        }
    }
    assert!(epoch2_packets > 0 && epoch2_packets < epoch1_packets, "{name}: seek doit sauter des paquets");

    // Arrêt propre par fermeture du tube de contrôle -> Cancel { epoch: 2 }.
    drop(ctrl_in_w);
    let cancel = read_packet_message(&mut pkt_out_r).expect("Cancel").expect("Some Cancel");
    session.receive(&cancel).expect("session cancel");
    assert_eq!(cancel, PacketMessage::Cancel { epoch: 2 }, "{name}");

    drop(pkt_in_w);
    drop(pkt_out_r);
    drop(ctrl_out_r);
    let res = handle.join().expect("thread demux");
    assert!(res.is_ok(), "{name}: {res:?}");
}

#[test]
fn cf2d1_1_continuous_demux_mkv_and_mov_h264_hevc_with_seek() {
    run_continuous_demux_and_seek("ZZ-TEST-1080p.mkv", reference_mkv_h264(), Container::Mkv, Codec::H264);
    run_continuous_demux_and_seek("ZZ-TEST-1080p-hevc.mkv", reference_mkv_hevc(), Container::Mkv, Codec::Hevc);
    run_continuous_demux_and_seek("ZZ-TEST-1080p.mov", reference_mov_h264(), Container::Mov, Codec::H264);
    run_continuous_demux_and_seek("ZZ-TEST-1080p-hevc.mov", reference_mov_hevc(), Container::Mov, Codec::Hevc);
}

#[test]
fn cf2d1_1_credit_backpressure_blocks_at_window_limit_and_resumes_on_credit() {
    // Flux MOV de 300 paquets (> MAX_PACKET_QUEUE_ITEMS = 64) sans aucun Credit au départ :
    // le producteur ne doit jamais dépasser 64 trames ni 32 Mio en vol, puis reprendre dès qu'un Credit arrive.
    let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
    let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
    let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
    let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

    let handle = thread::spawn(move || {
        serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
            Ok(Cursor::new(reference_mov_h264()))
        })
    });

    write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
    ctrl_in_w.flush().expect("flush");
    assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
    write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
    ctrl_in_w.flush().expect("flush");
    assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

    // Thread lecteur des paquets pour mesurer exactement combien de trames arrivent sans Credit.
    let (tx, rx) = mpsc::channel();
    let reader_handle = thread::spawn(move || {
        while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });

    let mut received = 0usize;
    let mut queued_bytes = 0usize;
    for _ in 0..MAX_PACKET_QUEUE_ITEMS {
        let msg = rx.recv_timeout(WAIT).expect("trame dans la fenetre initiale");
        received += 1;
        queued_bytes += msg.queued_bytes();
    }
    assert_eq!(received, MAX_PACKET_QUEUE_ITEMS);
    assert!(queued_bytes <= MAX_PACKET_QUEUE_BYTES);

    // Sans Credit, aucune 65e trame ne doit arriver.
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "le producteur doit bloquer une fois le budget de 64 trames atteint"
    );

    // Envoie un Credit de 1 paquet : exactement 1 paquet supplémentaire doit arriver.
    write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 1, packets: 1, bytes: 1024 * 1024 })
        .expect("credit");
    pkt_in_w.flush().expect("flush");
    let extra = rx.recv_timeout(WAIT).expect("paquet debloque apres Credit");
    assert!(matches!(extra, PacketMessage::VideoPacket(_)));

    // Un Seek pendant l'attente de Credit ne doit pas provoquer d'interblocage.
    write_message(&mut ctrl_in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 })
        .expect("Seek");
    ctrl_in_w.flush().expect("flush");
    // Rendre du crédit pour laisser passer le StreamInit de l'époque 2.
    write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 2, packets: 4, bytes: 1024 * 1024 })
        .expect("credit epoch 2");
    pkt_in_w.flush().expect("flush");
    let mut saw_epoch2 = false;
    while let Ok(msg) = rx.recv_timeout(WAIT) {
        if matches!(&msg, PacketMessage::StreamInit(s) if s.epoch == 2) {
            saw_epoch2 = true;
            break;
        }
    }
    assert!(saw_epoch2, "Seek doit reveiller le producteur bloque sur Credit");

    drop(ctrl_in_w);
    drop(pkt_in_w);
    drop(rx);
    let _ = reader_handle.join();
    let res = handle.join().expect("thread demux");
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn cf2d1_1_stale_epoch_credits_are_ignored_and_reset_on_seek() {
    let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
    let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
    let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
    let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

    let handle = thread::spawn(move || {
        serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
            Ok(Cursor::new(reference_mkv_h264()))
        })
    });

    write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
    ctrl_in_w.flush().expect("flush");
    assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
    write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
    ctrl_in_w.flush().expect("flush");
    assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

    let (tx, rx) = mpsc::channel();
    let reader_handle = thread::spawn(move || {
        while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });

    // Consomme l'époque 1 jusqu'à Eos (la fenêtre initiale de 64 paquets suffit pour reference_mkv_h264).
    loop {
        let msg = rx.recv_timeout(WAIT).expect("msg epoch 1");
        if matches!(msg, PacketMessage::Eos { epoch: 1 }) {
            break;
        }
    }

    // Envoie Seek -> époque 2, puis un crédit périmé d'époque 1 : il ne doit PAS alimenter l'époque 2.
    write_message(&mut ctrl_in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 })
        .expect("Seek");
    ctrl_in_w.flush().expect("flush");
    write_packet_message(
        &mut pkt_in_w,
        &PacketMessage::Credit {
            epoch: 1,
            packets: MAX_PACKET_QUEUE_ITEMS as u32,
            bytes: MAX_PACKET_QUEUE_BYTES as u32,
        },
    )
    .expect("stale credit epoch 1");
    pkt_in_w.flush().expect("flush");

    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "les credits doivent etre remis a zero au Seek et un Credit d'epoque 1 doit etre ignore en epoque 2"
    );

    // Envoie un crédit d'époque 2 pour exactement 2 trames (StreamInit + 1 VideoPacket).
    write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 2, packets: 2, bytes: 1024 * 1024 })
        .expect("credit epoch 2");
    pkt_in_w.flush().expect("flush");

    let init2 = rx.recv_timeout(WAIT).expect("StreamInit 2");
    assert!(matches!(init2, PacketMessage::StreamInit(ref s) if s.epoch == 2), "{init2:?}");
    let pkt2 = rx.recv_timeout(WAIT).expect("VideoPacket 2");
    assert!(matches!(pkt2, PacketMessage::VideoPacket(ref p) if p.epoch == 2 && p.discontinuity && p.is_keyframe));
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "le producteur doit bloquer apres les 2 trames accordees en epoque 2"
    );

    drop(ctrl_in_w);
    drop(pkt_in_w);
    drop(rx);
    let _ = reader_handle.join();
    let res = handle.join().expect("thread demux");
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn cf2d1_1_credit_backpressure_saturates_32_mib_byte_budget() {
    // 5 trames clés de 8 Mio chacune (40 Mio > MAX_PACKET_QUEUE_BYTES = 32 Mio, 5 << 64 trames).
    let mkv = synthetic_mkv_with_frames(5, 8 * 1024 * 1024);

    let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
    let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
    let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
    let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

    let handle = thread::spawn(move || {
        serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
            Ok(Cursor::new(mkv))
        })
    });

    write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
    ctrl_in_w.flush().expect("flush");
    assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
    write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
    ctrl_in_w.flush().expect("flush");
    assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

    let (tx, rx) = mpsc::channel();
    let reader_handle = thread::spawn(move || {
        while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });

    // Hello (0 o) + StreamInit (~17 o) + 3 * 8 Mio = 24 Mio + 17 o <= 32 Mio ;
    // la 4e trame de 8 Mio dépasserait 32 Mio et doit bloquer malgré < 64 trames.
    let hello = rx.recv_timeout(WAIT).expect("Hello");
    assert_eq!(hello, PacketMessage::Hello { role: Role::Analyze });
    let init = rx.recv_timeout(WAIT).expect("StreamInit");
    let mut queued_bytes = init.queued_bytes();
    for _ in 0..3 {
        let pkt = rx.recv_timeout(WAIT).expect("VideoPacket dans les 32 Mio");
        assert!(matches!(pkt, PacketMessage::VideoPacket(_)));
        queued_bytes += pkt.queued_bytes();
    }
    assert!(queued_bytes <= MAX_PACKET_QUEUE_BYTES);
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "la 4e trame de 8 Mio doit bloquer sur le budget de 32 Mio"
    );

    // Rend 8 Mio de crédit -> exactement la 4e trame se débloque.
    write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 1, packets: 1, bytes: 8 * 1024 * 1024 })
        .expect("credit 8 Mio");
    pkt_in_w.flush().expect("flush");
    let fourth = rx.recv_timeout(WAIT).expect("4e trame debloquee apres Credit 8 Mio");
    assert!(matches!(fourth, PacketMessage::VideoPacket(_)));
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "la 5e trame doit encore bloquer tant qu'aucun autre Credit n'arrive"
    );

    drop(ctrl_in_w);
    drop(pkt_in_w);
    drop(rx);
    let _ = reader_handle.join();
    let res = handle.join().expect("thread demux");
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn cf2d1_1_stalled_reader_full_pipe_stays_reactive_to_cancel_and_seek() {
    // 20 trames clés de 64 Kio (1,28 Mio >> tampon de tube OS) pour saturer le tube sans lecteur actif.
    let mkv_cancel = synthetic_mkv_with_frames(20, 64 * 1024);
    let mkv_seek = mkv_cancel.clone();

    // 1) Lecteur muet + fermeture contrôle -> arrêt rapide sans interblocage et émission de Cancel.
    {
        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, _pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let (done_tx, done_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let res =
                serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
                    Ok(Cursor::new(mkv_cancel))
                });
            let _ = done_tx.send(res);
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        ctrl_in_w.flush().expect("flush");
        assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

        // Ne lit rien sur pkt_out_r pour laisser le tube OS se remplir complètement.
        thread::sleep(Duration::from_millis(150));

        // Ferme le contrôle pendant que le tube paquets est plein : la boucle doit sortir sans bloquer.
        drop(ctrl_in_w);
        let res = done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("la boucle demux doit rester reactive a Cancel meme quand le tube paquets est plein");
        assert!(res.is_ok(), "{res:?}");

        // En vidant ensuite pkt_out_r, on retrouve bien Cancel { epoch: 1 }.
        let mut saw_cancel = false;
        while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
            if msg == (PacketMessage::Cancel { epoch: 1 }) {
                saw_cancel = true;
                break;
            }
        }
        assert!(saw_cancel, "Cancel doit etre emis apres fermeture controle sur tube plein");
        drop(pkt_out_r);
        drop(ctrl_out_r);
        let _ = handle.join();
    }

    // 2) Lecteur muet + Seek -> la boucle traite le Seek, purge la file d'époque 1 et produit l'époque 2.
    {
        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let handle = thread::spawn(move || {
            serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
                Ok(Cursor::new(mkv_seek))
            })
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        ctrl_in_w.flush().expect("flush");
        assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

        // Laisse le tube OS se saturer sans lire pkt_out_r.
        thread::sleep(Duration::from_millis(150));

        // Envoie Seek -> époque 2 et crédits époque 2 pendant que le tube est plein.
        write_message(&mut ctrl_in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 10_000_000 })
            .expect("Seek sur tube plein");
        ctrl_in_w.flush().expect("flush");
        write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 2, packets: 16, bytes: 2 * 1024 * 1024 })
            .expect("credit epoch 2");
        pkt_in_w.flush().expect("flush");
        thread::sleep(Duration::from_millis(100));

        // Le lecteur reprend : il ne doit pas recevoir les 20 trames d'époque 1 mais basculer vite en époque 2.
        let mut epoch1_video_pkts = 0usize;
        let mut saw_epoch2_init = false;
        let mut saw_epoch2_pkt = false;
        while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
            match msg {
                PacketMessage::VideoPacket(p) if p.epoch == 1 => epoch1_video_pkts += 1,
                PacketMessage::StreamInit(s) if s.epoch == 2 => saw_epoch2_init = true,
                PacketMessage::VideoPacket(p) if p.epoch == 2 => {
                    assert!(p.discontinuity && p.is_keyframe);
                    saw_epoch2_pkt = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_epoch2_init && saw_epoch2_pkt, "Seek sur tube plein doit basculer sur l'epoque 2");
        assert!(
            epoch1_video_pkts < 20,
            "les trames d'epoque 1 encore en file doivent etre purgees au Seek (recu {epoch1_video_pkts})"
        );

        drop(ctrl_in_w);
        drop(pkt_in_w);
        drop(pkt_out_r);
        drop(ctrl_out_r);
        let res = handle.join().expect("thread demux seek");
        assert!(res.is_ok(), "{res:?}");
    }
}

#[test]
fn cf2d1_1_serve_demux_stdio_multiplexes_credit_and_seek() {
    let (in_r, mut in_w) = io::pipe().expect("pipe in");
    let (mut out_r, out_w) = io::pipe().expect("pipe out");

    let handle = thread::spawn(move || {
        serve_demux_stdio(in_r, out_w, DemuxStreamConfig::default(), |_| Ok(Cursor::new(reference_mkv_h264())))
    });

    write_message(&mut in_w, &Message::Hello { role: Role::Main }).expect("Hello");
    in_w.flush().expect("flush");
    assert_eq!(read_message(&mut out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));

    write_message(&mut in_w, &Message::Open { epoch: 1, file_handle: 9, start_us: 0 }).expect("Open");
    in_w.flush().expect("flush");
    let probe_msg = read_message(&mut out_r).expect("Probe").expect("Some Probe");
    assert!(matches!(probe_msg, Message::Probe(ref p) if p.container == Container::Mkv));

    // La suite sur stdout est du pur PacketMessage v1.
    let mut session = PacketSession::new();
    let hello = read_packet_message(&mut out_r).expect("pkt hello").expect("Some");
    session.receive(&hello).expect("session hello");
    let init1 = read_packet_message(&mut out_r).expect("init1").expect("Some");
    session.receive(&init1).expect("session init1");
    loop {
        let msg = read_packet_message(&mut out_r).expect("pkt").expect("Some");
        session.receive(&msg).expect("session");
        if matches!(msg, PacketMessage::Eos { epoch: 1 }) {
            break;
        }
        write_packet_message(&mut in_w, &PacketMessage::Credit { epoch: 1, packets: 1, bytes: 64 * 1024 })
            .expect("credit");
        in_w.flush().expect("flush");
    }

    // Envoie un Seek v3 sur le même stdin, puis un crédit d'époque 2 (remis à zéro au Seek).
    write_message(&mut in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 }).expect("Seek");
    in_w.flush().expect("flush");
    write_packet_message(&mut in_w, &PacketMessage::Credit { epoch: 2, packets: 8, bytes: 1024 * 1024 })
        .expect("credit epoch 2");
    in_w.flush().expect("flush");
    let init2 = read_packet_message(&mut out_r).expect("init2").expect("Some");
    session.receive(&init2).expect("session init2");
    assert!(matches!(init2, PacketMessage::StreamInit(ref s) if s.epoch == 2));
    let first_after_seek = read_packet_message(&mut out_r).expect("pkt2").expect("Some");
    session.receive(&first_after_seek).expect("session pkt2");
    assert!(matches!(
        first_after_seek,
        PacketMessage::VideoPacket(ref p) if p.epoch == 2 && p.discontinuity && p.is_keyframe
    ));

    drop(in_w);
    drop(out_r);
    let _ = handle.join().expect("thread stdio");
}

struct ReadTracker {
    bytes: Mutex<usize>,
    cv: Condvar,
}

impl ReadTracker {
    fn new() -> Arc<Self> {
        Arc::new(Self { bytes: Mutex::new(0), cv: Condvar::new() })
    }

    fn record(&self, n: usize) {
        if n == 0 {
            return;
        }
        let mut bytes = self.bytes.lock().expect("lock read bytes");
        *bytes = bytes.saturating_add(n);
        self.cv.notify_all();
    }

    fn wait_at_least(&self, min_bytes: usize, timeout: Duration) -> (bool, usize) {
        let guard = self.bytes.lock().expect("lock read bytes");
        let (guard, _) = self.cv.wait_timeout_while(guard, timeout, |b| *b < min_bytes).expect("wait min bytes");
        (*guard >= min_bytes, *guard)
    }

    fn wait_quiescent(&self, quiet: Duration, timeout: Duration) -> (bool, usize) {
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self.bytes.lock().expect("lock read bytes");
        loop {
            let before = *guard;
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return (false, before);
            }
            let step = quiet.min(remaining);
            let (next, _) = self.cv.wait_timeout_while(guard, step, |b| *b == before).expect("wait quiescent");
            guard = next;
            if *guard == before {
                return (true, before);
            }
        }
    }
}

fn write_packet_counted(w: &mut impl Write, msg: &PacketMessage) -> usize {
    let mut buf = Vec::new();
    write_packet_message(&mut buf, msg).expect("encode packet");
    w.write_all(&buf).expect("write packet");
    buf.len()
}

struct CountingReader<R> {
    inner: R,
    tracker: Arc<ReadTracker>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.tracker.record(n);
        Ok(n)
    }
}

impl<R: Seek> Seek for CountingReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct WriteGateState {
    blocked: bool,
    entered: bool,
}

struct WriteGate {
    state: Mutex<WriteGateState>,
    cv: Condvar,
}

impl WriteGate {
    fn new_blocked() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(WriteGateState { blocked: true, entered: false }), cv: Condvar::new() })
    }

    fn wait_until_blocked(&self, timeout: Duration) -> bool {
        let guard = self.state.lock().expect("lock gate");
        let (guard, _) = self.cv.wait_timeout_while(guard, timeout, |s| !s.entered).expect("wait entered");
        guard.entered
    }

    fn release(&self) {
        let mut state = self.state.lock().expect("lock gate");
        state.blocked = false;
        self.cv.notify_all();
    }
}

struct GatedWriter<W> {
    inner: W,
    gate: Arc<WriteGate>,
}

impl<W: Write> Write for GatedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        {
            let mut state = self.gate.state.lock().expect("lock gate");
            if !state.entered {
                state.entered = true;
                self.gate.cv.notify_all();
            }
            drop(self.gate.cv.wait_while(state, |s| s.blocked).expect("wait gate"));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[test]
fn cf2d1_1_outbox_enforces_frame_and_byte_limits_under_excess_credits_and_blocked_writer() {
    // 1) Limite 64 trames : 180 trames de 4 Kio, ecriture bloquee, credits en exces.
    {
        let mkv = synthetic_mkv_with_frames(180, 4 * 1024);
        let tracker = ReadTracker::new();
        let tracker_srv = Arc::clone(&tracker);
        let credit_tracker = ReadTracker::new();
        let credit_tracker_srv = Arc::clone(&credit_tracker);
        let gate = WriteGate::new_blocked();
        let gate_srv = Arc::clone(&gate);

        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let handle = thread::spawn(move || {
            let gated_out = GatedWriter { inner: pkt_out_w, gate: gate_srv };
            let tracked_pkt_in = CountingReader { inner: pkt_in_r, tracker: credit_tracker_srv };
            serve_demux_stream(ctrl_in_r, ctrl_out_w, tracked_pkt_in, gated_out, DemuxStreamConfig::default(), |_| {
                Ok(CountingReader { inner: Cursor::new(mkv), tracker: tracker_srv })
            })
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        ctrl_in_w.flush().expect("flush");
        assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

        assert!(gate.wait_until_blocked(WAIT), "le writer doit atteindre le point de blocage");

        // Envoie des credits massifs pendant que l'ecriture est bloquee :
        // chaque salve recharge credit_packets/credit_bytes apres consommation, ce qui ferait
        // deborder outbox au-dela de 64 trames si outbox n'appliquait pas ses propres limites.
        let excess_credit = PacketMessage::Credit {
            epoch: 1,
            packets: MAX_PACKET_QUEUE_ITEMS as u32,
            bytes: MAX_PACKET_QUEUE_BYTES as u32,
        };
        let mut sent_credit_bytes = 0usize;
        for _ in 0..3 {
            sent_credit_bytes += write_packet_counted(&mut pkt_in_w, &excess_credit);
        }
        pkt_in_w.flush().expect("flush");

        // Attend sur condition que le producteur ait effectivement rempli l'outbox (sinon echec du test).
        let min_expected_bytes = 63 * 4 * 1024;
        let (reached, read_so_far) = tracker.wait_at_least(min_expected_bytes, WAIT);
        assert!(
            reached,
            "producteur trop lent ou bloque avant le remplissage de l'outbox : {read_so_far} octets lus (< {min_expected_bytes})"
        );

        // Envoie des credits supplementaires une fois l'outbox pleine (+ 1 sentinelle dont la lecture
        // garantit que les 3 precedents ont deja ete appliques via add_credit + notify_all).
        for _ in 0..4 {
            sent_credit_bytes += write_packet_counted(&mut pkt_in_w, &excess_credit);
        }
        pkt_in_w.flush().expect("flush");

        let (credits_consumed, _) = credit_tracker.wait_at_least(sent_credit_bytes, WAIT);
        assert!(credits_consumed, "les credits en exces n'ont pas ete consommes avant l'echeance");

        // Synchronise la mesure sur l'état du producteur : attend que les lectures sur le fichier
        // se stabilisent (producteur bloqué sur la borne 64 trames de l'outbox) avant de mesurer.
        let (quiescent, read_while_blocked) = tracker.wait_quiescent(Duration::from_millis(150), WAIT);
        assert!(quiescent, "le producteur ne s'est pas stabilisé sur la borne 64 trames ({read_while_blocked} octets)");

        // 1 trame en vol dans le writer + <= 64 dans outbox + 1 lue en attente d'enfilement <= ~66 trames (~270 Kio + en-tetes),
        // jamais les 180 trames (~740 Kio) du fichier.
        let max_expected_bytes = 70 * 4 * 1024 + 64 * 1024;
        assert!(
            read_while_blocked <= max_expected_bytes,
            "outbox a depasse la limite de 64 trames malgre l'ecriture bloquee : {read_while_blocked} octets lus (> {max_expected_bytes})"
        );

        // Debloque l'ecriture et verifie que le flux reprend jusqu'a Eos sans interblocage.
        let (tx, rx) = mpsc::channel();
        let reader_handle = thread::spawn(move || {
            while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        gate.release();

        let mut received_video = 0usize;
        let mut saw_eos = false;
        while let Ok(msg) = rx.recv_timeout(WAIT) {
            match msg {
                PacketMessage::VideoPacket(_) => {
                    received_video += 1;
                    let _ = write_packet_message(
                        &mut pkt_in_w,
                        &PacketMessage::Credit { epoch: 1, packets: 1, bytes: 8 * 1024 },
                    );
                    let _ = pkt_in_w.flush();
                }
                PacketMessage::Eos { epoch: 1 } => {
                    saw_eos = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            saw_eos && received_video == 180,
            "reprise apres deblocage incomplete : eos={saw_eos}, pkts={received_video}"
        );

        drop(ctrl_in_w);
        drop(pkt_in_w);
        drop(rx);
        let _ = reader_handle.join();
        assert!(handle.join().expect("thread demux").is_ok());
    }

    // 2) Limite 32 Mio : 10 trames de 8 Mio (80 Mio), ecriture bloquee, credits en exces.
    {
        let frame_size = 8 * 1024 * 1024;
        let mkv = synthetic_mkv_with_frames(10, frame_size);
        let tracker = ReadTracker::new();
        let tracker_srv = Arc::clone(&tracker);
        let credit_tracker = ReadTracker::new();
        let credit_tracker_srv = Arc::clone(&credit_tracker);
        let gate = WriteGate::new_blocked();
        let gate_srv = Arc::clone(&gate);

        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let handle = thread::spawn(move || {
            let gated_out = GatedWriter { inner: pkt_out_w, gate: gate_srv };
            let tracked_pkt_in = CountingReader { inner: pkt_in_r, tracker: credit_tracker_srv };
            serve_demux_stream(ctrl_in_r, ctrl_out_w, tracked_pkt_in, gated_out, DemuxStreamConfig::default(), |_| {
                Ok(CountingReader { inner: Cursor::new(mkv), tracker: tracker_srv })
            })
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        ctrl_in_w.flush().expect("flush");
        assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

        assert!(gate.wait_until_blocked(WAIT), "le writer doit atteindre le point de blocage");

        let excess_credit = PacketMessage::Credit {
            epoch: 1,
            packets: MAX_PACKET_QUEUE_ITEMS as u32,
            bytes: MAX_PACKET_QUEUE_BYTES as u32,
        };
        let mut sent_credit_bytes = 0usize;
        for _ in 0..3 {
            sent_credit_bytes += write_packet_counted(&mut pkt_in_w, &excess_credit);
        }
        pkt_in_w.flush().expect("flush");

        // Attend sur condition que le producteur ait effectivement rempli l'outbox jusqu'au plafond octets.
        let min_expected_bytes = 3 * frame_size;
        let (reached, read_so_far) = tracker.wait_at_least(min_expected_bytes, WAIT);
        assert!(
            reached,
            "producteur trop lent ou bloque avant le remplissage de l'outbox 32 Mio : {read_so_far} octets lus (< {min_expected_bytes})"
        );

        for _ in 0..4 {
            sent_credit_bytes += write_packet_counted(&mut pkt_in_w, &excess_credit);
        }
        pkt_in_w.flush().expect("flush");

        let (credits_consumed, _) = credit_tracker.wait_at_least(sent_credit_bytes, WAIT);
        assert!(credits_consumed, "les credits en exces n'ont pas ete consommes avant l'echeance");

        // Synchronise la mesure sur l'état du producteur : attend la stabilisation sur la borne 32 Mio.
        let (quiescent, read_while_blocked) = tracker.wait_quiescent(Duration::from_millis(150), WAIT);
        assert!(quiescent, "le producteur ne s'est pas stabilisé sur la borne 32 Mio ({read_while_blocked} octets)");

        // Au plus 3 trames de 8 Mio dans outbox (24 Mio + StreamInit <= 32 Mio) + 1 trame lue en attente (8 Mio) = ~32 Mio,
        // jamais les 10 trames (80 Mio).
        let max_expected_bytes = MAX_PACKET_QUEUE_BYTES + frame_size + 2 * 1024 * 1024;
        assert!(
            read_while_blocked <= max_expected_bytes,
            "outbox a depasse la limite de 32 Mio malgre l'ecriture bloquee : {read_while_blocked} octets lus (> {max_expected_bytes})"
        );

        gate.release();
        drop(ctrl_in_w);
        drop(pkt_in_w);
        drop(pkt_out_r);
        drop(ctrl_out_r);
        assert!(handle.join().expect("thread demux").is_ok());
    }
}

#[test]
fn cf2d1_1_early_seek_after_probe_preserves_hello_and_continues_session() {
    let mkv_template = synthetic_mkv_with_frames(12, 4 * 1024);

    for iter in 0..15 {
        let mkv = mkv_template.clone();
        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, mut pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let handle = thread::spawn(move || {
            serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
                Ok(Cursor::new(mkv))
            })
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));

        // Envoie Open + Seek immediatement dans le flux pour provoquer l'arrivee du Seek des la fin de Probe.
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        write_message(&mut ctrl_in_w, &Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 })
            .expect("early Seek");
        ctrl_in_w.flush().expect("flush");
        write_packet_message(&mut pkt_in_w, &PacketMessage::Credit { epoch: 2, packets: 16, bytes: 1024 * 1024 })
            .expect("credit epoch 2");
        pkt_in_w.flush().expect("flush");

        assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

        // Le canal paquets v1 doit commencer par Hello (jamais purge), sans Cancel, puis basculer sur l'epoque 2.
        let (tx, rx) = mpsc::channel();
        let reader_handle = thread::spawn(move || {
            while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });

        let mut session = PacketSession::new();
        let first = rx
            .recv_timeout(WAIT)
            .unwrap_or_else(|e| panic!("iter {iter}: aucun 1er message paquets avant echeance ({e:?})"));
        assert_eq!(
            first,
            PacketMessage::Hello { role: Role::Analyze },
            "iter {iter}: le 1er message doit etre Hello v1 (jamais purge ni remplace par Cancel)"
        );
        session.receive(&first).expect("session Hello");

        let mut saw_epoch2_init = false;
        loop {
            let msg = rx
                .recv_timeout(WAIT)
                .unwrap_or_else(|e| panic!("iter {iter}: attente paquet epoque 2 expiree ({e:?})"));
            assert!(
                !matches!(msg, PacketMessage::Cancel { .. }),
                "iter {iter}: un Seek tot ne doit pas annuler la session ({msg:?})"
            );
            session
                .receive(&msg)
                .unwrap_or_else(|e| panic!("iter {iter}: message invalide pour le decodeur ({e:?}): {msg:?}"));
            match msg {
                PacketMessage::StreamInit(s) if s.epoch == 2 => saw_epoch2_init = true,
                PacketMessage::VideoPacket(p) if p.epoch == 2 => {
                    assert!(p.is_keyframe && p.discontinuity);
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_epoch2_init, "iter {iter}: Seek tot doit produire StreamInit d'epoque 2 avant VideoPacket");

        drop(ctrl_in_w);
        drop(pkt_in_w);
        drop(rx);
        drop(ctrl_out_r);
        assert!(handle.join().expect("thread demux").is_ok());
        let _ = reader_handle.join();
    }
}

// --- CF2d.1-2 : Fichiers hostiles (lacing en cours de flux, EBML falsifié, Cluster inconnu, MOV fragmenté) ---

#[test]
fn cf2d1_2_hostile_mkv_mid_stream_lacing_emits_typed_error_without_panic() {
    let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
    let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
    let (pkt_in_r, _pkt_in_w) = io::pipe().expect("pipe pkt_in");
    let (mut pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

    let handle = thread::spawn(move || {
        serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
            Ok(Cursor::new(hostile_mkv_mid_stream_lacing()))
        })
    });

    write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
    ctrl_in_w.flush().expect("flush");
    assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
    write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
    ctrl_in_w.flush().expect("flush");
    assert!(matches!(read_message(&mut ctrl_out_r).expect("Probe"), Some(Message::Probe(_))));

    let mut saw_error = None;
    while let Ok(Some(msg)) = read_packet_message(&mut pkt_out_r) {
        if let PacketMessage::Error { code } = msg {
            saw_error = Some(code);
            break;
        }
    }
    assert_eq!(saw_error, Some(ErrorCode::UnsupportedFormat));

    drop(ctrl_in_w);
    drop(pkt_out_r);
    drop(ctrl_out_r);
    let res = handle.join().expect("thread hostile");
    assert!(res.is_ok(), "{res:?}");
}

#[test]
fn cf2d1_2_hostile_mkv_and_frag_mov_rejected_with_typed_error_at_probe_or_open() {
    for (name, bytes, expected_codes) in [
        (
            "ZZ-TEST-hostile-ebml-size.mkv",
            hostile_mkv_forged_ebml_size(),
            &[ErrorCode::LimitExceeded, ErrorCode::CorruptMedia][..],
        ),
        (
            "ZZ-TEST-hostile-unknown-cluster.mkv",
            hostile_mkv_unknown_cluster_with_trailing_data(),
            &[ErrorCode::CorruptMedia][..],
        ),
        ("ZZ-TEST-frag.mov", fragmented_mov_moof(), &[ErrorCode::UnsupportedFormat][..]),
    ] {
        let (ctrl_in_r, mut ctrl_in_w) = io::pipe().expect("pipe ctrl_in");
        let (mut ctrl_out_r, ctrl_out_w) = io::pipe().expect("pipe ctrl_out");
        let (pkt_in_r, _pkt_in_w) = io::pipe().expect("pipe pkt_in");
        let (_pkt_out_r, pkt_out_w) = io::pipe().expect("pipe pkt_out");

        let handle = thread::spawn(move || {
            serve_demux_stream(ctrl_in_r, ctrl_out_w, pkt_in_r, pkt_out_w, DemuxStreamConfig::default(), |_| {
                Ok(Cursor::new(bytes))
            })
        });

        write_message(&mut ctrl_in_w, &Message::Hello { role: Role::Main }).expect("Hello");
        ctrl_in_w.flush().expect("flush");
        assert_eq!(read_message(&mut ctrl_out_r).expect("Hello analyze"), Some(Message::Hello { role: Role::Analyze }));
        write_message(&mut ctrl_in_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("Open");
        ctrl_in_w.flush().expect("flush");

        let resp = read_message(&mut ctrl_out_r).expect("Error").expect("Some Error");
        match resp {
            Message::Error { code } => {
                assert!(expected_codes.contains(&code), "{name}: code inattendu {code:?}");
            }
            other => panic!("{name}: attendu Message::Error, recu {other:?}"),
        }
        drop(ctrl_in_w);
        drop(ctrl_out_r);
        let res = handle.join().expect("thread");
        assert!(res.is_ok(), "{name}: {res:?}");
    }
}

// --- CF2d.1-1 & CF2d.1-2 : Confinement AppContainer `utsushi.analyze` sur vrai binaire Windows -----

#[cfg(windows)]
mod windows_appcontainer {
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::time::Duration;

    use utsushi_analyze::corpus_mkv::{reference_mkv_h264, reference_mkv_hevc};
    use utsushi_analyze::corpus_mov::{fragmented_mov_moof, reference_mov_h264, reference_mov_hevc};
    use utsushi_ipc::{Codec, Container, ErrorCode, Message, Peer, Role};
    use utsushi_process::{
        AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
        ensure_appcontainer_profile, profile_ac_dir,
    };

    use super::{hostile_mkv_forged_ebml_size, hostile_mkv_unknown_cluster_with_trailing_data};

    const PROC_WAIT: Duration = Duration::from_secs(15);

    fn supervisor() -> &'static Supervisor {
        static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
        SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
    }

    struct StagedBin(PathBuf);

    impl StagedBin {
        fn stage(tag: &str, src: &str, name: &str) -> Self {
            Self::stage_for(tag, &AppContainerProfile::ANALYZE, src, name)
        }

        fn stage_for(tag: &str, profile: &AppContainerProfile, src: &str, name: &str) -> Self {
            ensure_appcontainer_profile(profile).expect("profil AppContainer");
            let dir = profile_ac_dir(profile).expect("AC").join(format!("ZZ-TEST-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("dossier stage");
            fs::copy(src, dir.join(name)).expect("copie binaire");
            Self(dir)
        }

        fn exe(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for StagedBin {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cf2d1_1_and_2_confined_analyze_child_probes_mkv_mov_and_rejects_hostiles() {
        let staged =
            StagedBin::stage("f2d1-analyze", env!("CARGO_BIN_EXE_utsushi-analyze-child"), "utsushi-analyze-child.exe");
        let temp_dir = std::env::temp_dir().join(format!("ZZ-TEST-f2d1-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).expect("temp_dir");

        // 1) Fichiers valides MKV et MOV (H.264 et HEVC) sous AppContainer `utsushi.analyze`.
        for (fname, bytes, expected_container, expected_codec) in [
            ("ZZ-TEST-1080p.mkv", reference_mkv_h264(), Container::Mkv, Codec::H264),
            ("ZZ-TEST-1080p-hevc.mkv", reference_mkv_hevc(), Container::Mkv, Codec::Hevc),
            ("ZZ-TEST-1080p.mov", reference_mov_h264(), Container::Mov, Codec::H264),
            ("ZZ-TEST-1080p-hevc.mov", reference_mov_hevc(), Container::Mov, Codec::Hevc),
        ] {
            let path = temp_dir.join(fname);
            fs::write(&path, bytes).expect("write");
            let file = File::open(&path).expect("open");

            let spec = ChildSpec {
                exe: staged.exe("utsushi-analyze-child.exe"),
                args: vec!["--demux-stream".to_owned()],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
            };
            let mut child = supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn");
            let tok = child.inspect_token().expect("inspect_token");
            assert!(tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000);
            assert!(child.matches_profile(&AppContainerProfile::ANALYZE).expect("matches_profile"));

            assert_eq!(child.next_event(PROC_WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
            child.open(&file, 1, 0).expect("open");
            match child.next_event(PROC_WAIT) {
                Some(Event::Message(Message::Probe(info))) => {
                    assert_eq!(info.container, expected_container, "{fname}");
                    let v = info.video.expect("video info");
                    assert_eq!(v.codec, expected_codec, "{fname}");
                    assert_eq!((v.width, v.height), (1920, 1080), "{fname}");
                    assert!(info.duration_ms >= 8_000, "{fname}");
                }
                other => panic!("{fname}: attendu Probe, recu {other:?}"),
            }
            child.stop();
            drop(file);
        }

        // 2) Fichiers hostiles MKV et MOV sous AppContainer `utsushi.analyze`.
        for (fname, bytes, allowed_codes) in [
            ("ZZ-TEST-frag.mov", fragmented_mov_moof(), &[ErrorCode::UnsupportedFormat][..]),
            (
                "ZZ-TEST-hostile-ebml.mkv",
                hostile_mkv_forged_ebml_size(),
                &[ErrorCode::LimitExceeded, ErrorCode::CorruptMedia][..],
            ),
            (
                "ZZ-TEST-hostile-cluster.mkv",
                hostile_mkv_unknown_cluster_with_trailing_data(),
                &[ErrorCode::CorruptMedia][..],
            ),
        ] {
            let path = temp_dir.join(fname);
            fs::write(&path, bytes).expect("write hostile");
            let file = File::open(&path).expect("open hostile");

            let spec = ChildSpec {
                exe: staged.exe("utsushi-analyze-child.exe"),
                args: vec!["--demux-stream".to_owned()],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
            };
            let mut child = supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn hostile");
            assert_eq!(child.next_event(PROC_WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
            child.open(&file, 1, 0).expect("open hostile");
            match child.next_event(PROC_WAIT) {
                Some(Event::Failed(Failure::Reported(code))) => {
                    assert!(allowed_codes.contains(&code), "{fname}: code inattendu {code:?}");
                }
                other => panic!("{fname}: attendu Failure::Reported, recu {other:?}"),
            }
            drop(file);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn cf2d1_2_demux_stream_refuses_unconfined_launch() {
        let out = Command::new(env!("CARGO_BIN_EXE_utsushi-analyze-child"))
            .arg("--demux-stream")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .expect("lancement utsushi-analyze-child --demux-stream hors AppContainer");

        assert_eq!(
            out.status.code(),
            Some(4),
            "--demux-stream doit refuser un lancement hors AppContainer avec le code 4"
        );
        assert!(out.stdout.is_empty(), "aucune sortie attendue avant refus de confinement");
    }

    #[test]
    fn cf2d1_2_demux_stream_refuses_wrong_appcontainer_profile() {
        let staged = StagedBin::stage_for(
            "f2d1-wrong-profile",
            &AppContainerProfile::DECODE,
            env!("CARGO_BIN_EXE_utsushi-analyze-child"),
            "utsushi-analyze-child.exe",
        );
        let spec = ChildSpec {
            exe: staged.exe("utsushi-analyze-child.exe"),
            args: vec!["--demux-stream".to_owned()],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
        };
        let mut child = supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn mauvais profil");
        assert!(child.matches_profile(&AppContainerProfile::DECODE).expect("matches decode"));
        assert!(!child.matches_profile(&AppContainerProfile::ANALYZE).expect("not analyze"));

        match child.next_event(PROC_WAIT) {
            Some(Event::Failed(Failure::IncompatibleHandshake(Some(4)))) | Some(Event::Failed(Failure::Exited(4))) => {}
            other => panic!("refus code 4 attendu sous profil utsushi.decode, recu {other:?}"),
        }
        child.stop();
    }

    #[test]
    fn cf2d1_2_appcontainer_analyze_blocks_disk_path_and_network_socket() {
        // `utsushi-analyze-child.exe` n'embarque aucun appel `File::open` ni socket (garanti par `tests/livraison.rs`) ;
        // ce test exerce le même profil noyau `utsushi.analyze` + `Policies::STRICT` et la même boucle
        // `serve_demux_stdio` via le binaire `test-child` dédié pour prouver les refus OS disque (CD2) et réseau (C18).
        let staged = StagedBin::stage(
            "f2d1-confinement",
            env!("CARGO_BIN_EXE_mov-demux-test-child"),
            "mov-demux-test-child.exe",
        );
        let temp = std::env::temp_dir().join(format!("ZZ-TEST-f2d1-disk-blocked-{}.mkv", std::process::id()));
        fs::write(&temp, reference_mkv_h264()).expect("write");
        let file = File::open(&temp).expect("open");

        let spec = ChildSpec {
            exe: staged.exe("mov-demux-test-child.exe"),
            args: vec!["--check-confinement".to_owned(), temp.to_string_lossy().into_owned()],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
        };
        let mut child = supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn confinement");
        assert!(child.matches_profile(&AppContainerProfile::ANALYZE).expect("matches_profile"));
        assert_eq!(child.next_event(PROC_WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
        child.open(&file, 1, 0).expect("open");
        match child.next_event(PROC_WAIT) {
            Some(Event::Message(Message::Probe(info))) => {
                assert_eq!(info.container, Container::Mkv);
            }
            other => panic!("le confinement OS doit bloquer disque+reseau et laisser passer Probe, recu {other:?}"),
        }
        child.stop();
        drop(file);
        let _ = fs::remove_file(&temp);
    }
}
