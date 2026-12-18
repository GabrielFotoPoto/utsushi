//! Test bout en bout du critère CF2b-1 (`docs/LOT-FORMATS.md:177`) :
//! GIVEN un fichier de synthèse `ZZ-TEST-1080p.mov` (H.264 ou HEVC, B-frames `ctts`, `moov` en fin de
//! fichier, `edts` simple de décalage initial)
//! WHEN il est lu par `MovDemuxer` et repositionné (`Seek` à 5 s) sur le canal de paquets F.2a
//! THEN les paquets sont produits sur le canal F.2a avec décalage `edts` appliqué, décodés sur GPU
//! jusqu'à `Eos` avec 0 inversion PTS, et le seek livre une image `pts >= 5 s`.
#![cfg(windows)]

mod commun;

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use commun::default_luid;
use utsushi_analyze::MovDemuxer;
use utsushi_analyze::corpus_mov::{reference_mov_h264, reference_mov_hevc};
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketMessage, PacketSession, read_packet_message_bounded,
    write_packet_message,
};
use utsushi_ipc::{Codec, Role};
use utsushi_media::mft::{ALLOWED_HEVC_APPX_FAMILIES, query_verified_appx_package};
use utsushi_process::{AppContainerProfile, PacketChild, Supervisor, ensure_appcontainer_profile, profile_ac_dir};

static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

fn packet_supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct StagedPacketDecode(PathBuf);

impl StagedPacketDecode {
    fn exe(&self) -> PathBuf {
        self.0.join("utsushi-decode.exe")
    }
}

impl Drop for StagedPacketDecode {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn staged_packet_decode() -> StagedPacketDecode {
    let profile = AppContainerProfile::DECODE;
    ensure_appcontainer_profile(&profile).expect("profil AppContainer decode");
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-f2b-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dossier stage f2b");
    let dst = dir.join("utsushi-decode.exe");
    fs::copy(env!("CARGO_BIN_EXE_utsushi-decode"), &dst).expect("copie binaire utsushi-decode");
    StagedPacketDecode(dir)
}

fn spawn_packet_child(staged: &StagedPacketDecode, luid: u64) -> PacketChild {
    let hevc_store_dir = ALLOWED_HEVC_APPX_FAMILIES
        .iter()
        .find_map(|family| query_verified_appx_package(family))
        .map(|pkg| pkg.install_dir);
    let child = packet_supervisor()
        .spawn_packet_decode(staged.exe(), luid, hevc_store_dir.as_deref())
        .expect("lancement utsushi-decode --packet-channel en AppContainer");
    let tok = child.inspect_token().expect("inspect_token fils --packet-channel");
    assert!(tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000);
    assert!(child.matches_profile(&AppContainerProfile::DECODE).expect("matches_profile decode"));
    child
}

// --- CF2b-1 (contrat F.2a sans GPU, exécuté en CI) -----------------------------------------------

/// CF2b-1 (sans GPU, actif en CI) : `MovDemuxer` sur `ZZ-TEST-1080p.mov` (H.264 et HEVC, B-frames
/// `ctts`, `moov` en fin de fichier, `edts` simple) -> sérialisation v1 sur le canal F.2a ->
/// validation `PacketSession` jusqu'à `Eos` (epoch 1), puis `Seek` à 5 s (epoch 2) -> `pts >= 5 s`.
#[test]
fn cf2b_1_given_mov_h264_et_hevc_when_streamed_on_f2a_wire_and_seek_5s_then_valid_to_eos() {
    let target_us = 5_000_000i64;
    for (codec_expected, bytes) in [(Codec::H264, reference_mov_h264()), (Codec::Hevc, reference_mov_hevc())] {
        let mut demux = MovDemuxer::open(Cursor::new(bytes)).expect("ouverture ZZ-TEST-1080p.mov");
        let track = demux.track().clone();
        assert_eq!(track.codec, codec_expected);

        let mut wire = Vec::new();
        write_packet_message(&mut wire, &PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
        write_packet_message(&mut wire, &PacketMessage::StreamInit(track.to_stream_init(1))).expect("StreamInit 1");
        let mut sent_epoch1 = 0usize;
        while let Some(pkt) = demux.next_packet().expect("next_packet epoch 1") {
            write_packet_message(&mut wire, &PacketMessage::VideoPacket(pkt.to_video_packet(1)))
                .expect("VideoPacket 1");
            sent_epoch1 += 1;
        }
        write_packet_message(&mut wire, &PacketMessage::Eos { epoch: 1 }).expect("Eos 1");

        demux.seek(target_us).expect("seek 5 s");
        write_packet_message(&mut wire, &PacketMessage::StreamInit(track.to_stream_init(2))).expect("StreamInit 2");
        let mut sent_epoch2 = 0usize;
        while let Some(pkt) = demux.next_packet().expect("next_packet epoch 2") {
            write_packet_message(&mut wire, &PacketMessage::VideoPacket(pkt.to_video_packet(2)))
                .expect("VideoPacket 2");
            sent_epoch2 += 1;
        }
        write_packet_message(&mut wire, &PacketMessage::Eos { epoch: 2 }).expect("Eos 2");

        // Relecture complète côté récepteur F.2a : validation du contrat v1 et de la machine d'états.
        let mut cursor = Cursor::new(wire);
        let mut session = PacketSession::new();
        let mut pts_epoch1 = Vec::with_capacity(sent_epoch1);
        let mut pts_epoch2 = Vec::with_capacity(sent_epoch2);
        let mut eos_epochs = Vec::new();
        let mut first_after_seek_discontinuity = false;
        let mut first_after_seek_keyframe = false;

        while let Some(msg) = read_packet_message_bounded(&mut cursor, MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES)
            .expect("décodage trame F.2a")
        {
            session.receive(&msg).expect("validation PacketSession F.2a");
            match msg {
                PacketMessage::VideoPacket(pkt) if pkt.epoch == 1 => pts_epoch1.push(pkt.pts_us),
                PacketMessage::VideoPacket(pkt) if pkt.epoch == 2 => {
                    if pts_epoch2.is_empty() {
                        first_after_seek_discontinuity = pkt.discontinuity;
                        first_after_seek_keyframe = pkt.is_keyframe;
                    }
                    pts_epoch2.push(pkt.pts_us);
                }
                PacketMessage::Eos { epoch } => eos_epochs.push(epoch),
                _ => {}
            }
        }

        assert_eq!(eos_epochs, vec![1, 2], "deux Eos attendus (lecture initiale + après seek)");
        assert_eq!(pts_epoch1.len(), sent_epoch1);
        assert_eq!(pts_epoch1[0], 0, "décalage edts appliqué : départ à 0 us");
        assert!(first_after_seek_keyframe, "le 1er paquet après seek doit être une image clé");
        assert!(first_after_seek_discontinuity, "le 1er paquet après seek doit porter discontinuity");
        assert!(pts_epoch2.iter().any(|&p| p >= target_us), "le seek doit livrer au moins un paquet pts >= 5 s");
    }
}

// --- CF2b-1 bout en bout GPU (canal F.2a réel -> utsushi-decode D3D11 NV12) ----------------------

fn generate_synthetic_1080p_mov(codec: Codec) -> TempFileGuard {
    let suffix = match codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        other => panic!("codec inattendu : {other:?}"),
    };
    let path = std::env::temp_dir().join(format!("ZZ-TEST-1080p-{suffix}-{}.mov", std::process::id()));
    let _ = fs::remove_file(&path);

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=30:duration=6",
    ]);
    match codec {
        Codec::H264 => {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-profile:v",
                "main",
                "-bf",
                "2",
                "-g",
                "30",
                "-keyint_min",
                "30",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        Codec::Hevc => {
            cmd.args([
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "keyint=30:min-keyint=30:bframes=2:scenecut=0:log-level=error",
                "-tag:v",
                "hvc1",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        _ => unreachable!(),
    }
    // Format MOV par défaut sans +faststart : `moov` en fin de fichier + `ctts` + `edts` simple.
    cmd.args(["-f", "mov"]).arg(&path);

    let status = cmd.status().expect("ffmpeg requis pour générer ZZ-TEST-1080p.mov synthétique");
    assert!(status.success(), "échec génération ZZ-TEST-1080p-{suffix}.mov");
    TempFileGuard(path)
}

fn run_cf2b_1_gpu_e2e(codec: Codec) {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mov_file = generate_synthetic_1080p_mov(codec);

    let file = File::open(&mov_file.0).expect("ouverture ZZ-TEST-1080p.mov");
    let mut demux = MovDemuxer::open(BufReader::new(file)).expect("MovDemuxer::open sur ZZ-TEST-1080p.mov");
    let track = demux.track().clone();
    assert_eq!(track.codec, codec);
    assert_eq!((track.width, track.height), (1920, 1080));

    let mut packets_epoch1 = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("démux phase 1") {
        packets_epoch1.push(pkt);
    }
    assert!(
        packets_epoch1.len() > MAX_PACKET_QUEUE_ITEMS,
        "assez de paquets ({}) pour exercer la contre-pression F.2a",
        packets_epoch1.len()
    );
    assert!(
        packets_epoch1.iter().any(|p| p.pts_us != p.dts_us),
        "le fichier MOV synthétique doit contenir des B-frames (ctts, PTS != DTS)"
    );

    let target_us = 5_000_000i64;
    demux.seek(target_us).expect("MovDemuxer::seek(5 s)");
    let mut packets_epoch2 = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("démux phase 2 après seek") {
        packets_epoch2.push(pkt);
    }
    assert!(!packets_epoch2.is_empty(), "paquets attendus après seek à 5 s");
    assert!(packets_epoch2[0].keyframe && packets_epoch2[0].discontinuity);

    let expected_phase1 = packets_epoch1.len();
    let expected_phase2 = packets_epoch2.len();
    let expected_phase2_last_pts = packets_epoch2.iter().map(|p| p.pts_us).max().expect("max pts phase 2");

    let luid = default_luid();
    let staged = staged_packet_decode();
    let mut child = spawn_packet_child(&staged, luid);
    let (mut child_stdin, child_stdout) = child.take_io().expect("tubes fils");

    let credits = Arc::new((Mutex::new((MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES, false)), Condvar::new()));
    let prod_credits = Arc::clone(&credits);

    let producer = thread::spawn(move || {
        let take_credit = |items: usize, bytes: usize| {
            let mut guard = prod_credits.0.lock().unwrap_or_else(|e| e.into_inner());
            while (guard.0 < items || guard.1 < bytes) && !guard.2 {
                guard = prod_credits.1.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.2 {
                return false;
            }
            guard.0 -= items;
            guard.1 -= bytes;
            true
        };

        assert!(take_credit(1, 0), "crédit Hello");
        write_packet_message(&mut child_stdin, &PacketMessage::Hello { role: Role::Analyze }).expect("Hello");

        // Phase 1 : lecture complète jusqu'à Eos (epoch 1).
        let init1 = track.to_stream_init(1);
        assert!(take_credit(1, init1.codec_private.len()), "crédit StreamInit 1");
        write_packet_message(&mut child_stdin, &PacketMessage::StreamInit(init1)).expect("StreamInit 1");
        child_stdin.flush().expect("flush init 1");
        for pkt in packets_epoch1 {
            let vp = pkt.to_video_packet(1);
            assert!(take_credit(1, vp.data.len()), "crédit VideoPacket 1");
            write_packet_message(&mut child_stdin, &PacketMessage::VideoPacket(vp)).expect("VideoPacket 1");
        }
        assert!(take_credit(1, 0), "crédit Eos 1");
        write_packet_message(&mut child_stdin, &PacketMessage::Eos { epoch: 1 }).expect("Eos 1");
        child_stdin.flush().expect("flush eos 1");

        // Phase 2 : seek à 5 s (epoch 2).
        let init2 = track.to_stream_init(2);
        assert!(take_credit(1, init2.codec_private.len()), "crédit StreamInit 2");
        write_packet_message(&mut child_stdin, &PacketMessage::StreamInit(init2)).expect("StreamInit 2");
        child_stdin.flush().expect("flush init 2");
        for pkt in packets_epoch2 {
            let vp = pkt.to_video_packet(2);
            assert!(take_credit(1, vp.data.len()), "crédit VideoPacket 2");
            write_packet_message(&mut child_stdin, &PacketMessage::VideoPacket(vp)).expect("VideoPacket 2");
        }
        assert!(take_credit(1, 0), "crédit Eos 2");
        write_packet_message(&mut child_stdin, &PacketMessage::Eos { epoch: 2 }).expect("Eos 2");
        child_stdin.flush().expect("flush eos 2");
    });

    let mut pts_phase1 = Vec::new();
    let mut pts_phase2 = Vec::new();
    let mut eos_count = 0usize;
    for line in BufReader::new(child_stdout).lines() {
        let line = line.expect("lecture stdout utsushi-decode");
        if let Some(pts_str) = line.strip_prefix("FRAME ") {
            let pts = pts_str.parse::<i64>().expect("pts entier");
            if eos_count == 0 {
                pts_phase1.push(pts);
            } else {
                pts_phase2.push(pts);
            }
        } else if let Some(rest) = line.strip_prefix("CREDIT ") {
            let mut parts = rest.split_whitespace();
            let items: usize = parts.next().expect("credit items").parse().expect("items");
            let bytes: usize = parts.next().expect("credit bytes").parse().expect("bytes");
            let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = (guard.0 + items).min(MAX_PACKET_QUEUE_ITEMS);
            guard.1 = (guard.1 + bytes).min(MAX_PACKET_QUEUE_BYTES);
            credits.1.notify_all();
        } else if line == "EOS" {
            eos_count += 1;
        } else {
            let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.2 = true;
            credits.1.notify_all();
            panic!("réponse inattendue de utsushi-decode : {line}");
        }
    }
    {
        let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.2 = true;
        credits.1.notify_all();
    }
    producer.join().expect("thread producteur");
    let exit_code = child.wait_exit(15_000).expect("attente fin utsushi-decode");
    assert_eq!(exit_code, 0, "utsushi-decode doit se terminer proprement (code={exit_code})");

    assert_eq!(eos_count, 2, "deux EOS attendus (lecture initiale + seek 5 s)");
    assert_eq!(pts_phase1.len(), expected_phase1, "toutes les images de la phase 1 décodées jusqu'à Eos");
    assert!(pts_phase1.windows(2).all(|w| w[0] < w[1]), "0 inversion PTS attendue sur la lecture complète");
    assert!(
        pts_phase1[0].abs() <= 100_000,
        "décalage edts appliqué : la première image doit démarrer près de 0 us (obtenu {})",
        pts_phase1[0]
    );

    assert!(!pts_phase2.is_empty() && pts_phase2.len() <= expected_phase2, "images après seek attendues");
    assert!(pts_phase2.windows(2).all(|w| w[0] < w[1]), "0 inversion PTS attendue après seek");
    assert_eq!(
        pts_phase2.last().copied(),
        Some(expected_phase2_last_pts),
        "le décodage après seek doit aller jusqu'à la dernière image avant Eos"
    );
    assert!(
        pts_phase2.iter().any(|&p| p >= target_us),
        "le seek à 5 s doit livrer une image décodée avec pts >= 5 s (max={:?})",
        pts_phase2.last()
    );
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2b_1_given_zz_test_1080p_mov_h264_when_demuxed_and_decoded_on_f2a_pipe_with_seek_5s_then_gpu_eos_and_pts_ge_5s() {
    run_cf2b_1_gpu_e2e(Codec::H264);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2b_1_given_zz_test_1080p_mov_hevc_when_demuxed_and_decoded_on_f2a_pipe_with_seek_5s_then_gpu_eos_and_pts_ge_5s() {
    run_cf2b_1_gpu_e2e(Codec::Hevc);
}
