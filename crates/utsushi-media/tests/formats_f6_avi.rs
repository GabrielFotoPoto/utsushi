//! Tests TDD du sous-lot F.6a dans `utsushi-media` :
//! - CF6-1 : lecture AVI H.264 dans `utsushi-decode` confine (AppContainer D10), sortie GPU NV12, seek et 0 fuite.
//! - CF6-3 : AVI corrompu/tronque -> erreur typee, 0 plantage, 0 fuite.
//! - CF6-4 : AVI DivX/Xvid (MPEG-4 Part 2) -> `UnsupportedFormat`, sans MFT tierce ni DirectShow.
//! - CF6-5 : liste blanche MFT sur `IMFSourceReader`.
#![cfg(windows)]

mod commun;

use std::fs::{self, File};
use std::io::Write;
use std::os::windows::io::IntoRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use commun::{Outcome, Player, ProcessStats, Step, default_luid, run_to_outcome, video};
use utsushi_analyze::MovDemuxer;
use utsushi_ipc::{Codec, ErrorCode};
use utsushi_media::Runtime;
use utsushi_media::annexb::{AviPackets, packet_to_annexb, parse_avcc};
use utsushi_media::gpu::Gpu;
use utsushi_media::handle_stream::OwnedFile;
use utsushi_media::mft::{
    ALLOWED_H264_MFT, ALLOWED_H264_MFT_CLSID, MftDecoder, MftIdentity, enumerate_mft_descriptors,
    is_allowed_system_h264_dll, open_first_matching_mft,
};
use utsushi_media::source::{Next, Source, fourcc_guid, is_excluded_video_subtype};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::Timeouts;
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, HANDLE};
use windows::Win32::Media::MediaFoundation::{
    MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTRegisterLocal,
    MFTUnregisterLocal, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{BOOL, GUID, IUnknown, implement, w};

fn quick() -> Timeouts {
    Timeouts {
        handshake: Duration::from_secs(10),
        probe: Duration::from_secs(10),
        frame: Duration::from_secs(10),
        fence: Duration::from_secs(5),
        ..Timeouts::default()
    }
}

fn push_chunk(dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(id);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        dst.push(0);
    }
}

fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.extend_from_slice(list_type);
    payload.extend_from_slice(body);
    let mut out = Vec::new();
    push_chunk(&mut out, b"LIST", &payload);
    out
}

/// Construit un conteneur RIFF/AVI minimal valide avec index `idx1` a partir de paquets video bruts.
fn mux_avi(width: u32, height: u32, fps: u32, fourcc: &[u8; 4], frames: &[(Vec<u8>, bool)]) -> Vec<u8> {
    mux_avi_with_private(width, height, fps, fourcc, &[], frames)
}

/// Comme `mux_avi`, avec les donnees privees du codec a la suite de l'en-tete `strf` (ex. `avcC`).
fn mux_avi_with_private(
    width: u32,
    height: u32,
    fps: u32,
    fourcc: &[u8; 4],
    codec_private: &[u8],
    frames: &[(Vec<u8>, bool)],
) -> Vec<u8> {
    let us_per_frame = 1_000_000 / fps;
    let total_frames = frames.len() as u32;

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&us_per_frame.to_le_bytes());
    avih[12..16].copy_from_slice(&0x0000_0010u32.to_le_bytes()); // AVIF_HASINDEX
    avih[16..20].copy_from_slice(&total_frames.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes()); // 1 stream
    avih[32..36].copy_from_slice(&width.to_le_bytes());
    avih[36..40].copy_from_slice(&height.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(fourcc);
    strh[20..24].copy_from_slice(&1u32.to_le_bytes()); // scale
    strh[24..28].copy_from_slice(&fps.to_le_bytes()); // rate
    strh[32..36].copy_from_slice(&total_frames.to_le_bytes());

    let mut strf = vec![0u8; 40];
    strf.extend_from_slice(codec_private);
    let strf_size = strf.len() as u32;
    strf[0..4].copy_from_slice(&strf_size.to_le_bytes());
    strf[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    strf[12..14].copy_from_slice(&1u16.to_le_bytes());
    strf[14..16].copy_from_slice(&24u16.to_le_bytes());
    strf[16..20].copy_from_slice(fourcc);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));
    let hdrl = make_list(b"hdrl", &hdrl_body);

    let mut movi_body = Vec::new();
    let mut idx1_body = Vec::new();
    for (data, is_keyframe) in frames {
        // Offset relatif au debut de la charge `movi` (4 octets "movi" inclus).
        let rel_offset = (4 + movi_body.len()) as u32;
        push_chunk(&mut movi_body, b"00dc", data);
        idx1_body.extend_from_slice(b"00dc");
        let flags: u32 = if *is_keyframe { 0x0000_0010 } else { 0 };
        idx1_body.extend_from_slice(&flags.to_le_bytes());
        idx1_body.extend_from_slice(&rel_offset.to_le_bytes());
        idx1_body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    let movi = make_list(b"movi", &movi_body);

    let mut riff_payload = Vec::new();
    riff_payload.extend_from_slice(b"AVI ");
    riff_payload.extend_from_slice(&hdrl);
    riff_payload.extend_from_slice(&movi);
    push_chunk(&mut riff_payload, b"idx1", &idx1_body);

    let mut file = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(riff_payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&riff_payload);
    file
}

fn temp_avi_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("utsushi-f6-avi-tests");
    fs::create_dir_all(&dir).expect("creation dossier temporaire");
    dir.join(format!("{name}-{}.avi", std::process::id()))
}

// --- Tests CI (sans GPU) : CF6-4 et CF6-5 ---------------------------------------------------------

/// Paquets d'un AVI portant un `avcC` dont les longueurs tiennent sur `nal_length_size` octets.
fn avi_packets(nal_length_size: usize) -> AviPackets {
    let mut config = parse_avcc(&utsushi_analyze::corpus_mkv::avcc_synthetic(100, 1, 0, 0)).expect("avcC");
    config.nal_length_size = nal_length_size;
    AviPackets::new(Some(config))
}

#[test]
fn given_an_avi_with_avcc_when_its_packets_are_converted_then_both_layouts_are_accepted_and_garbage_refused() {
    let config = parse_avcc(&utsushi_analyze::corpus_mkv::avcc_synthetic(100, 1, 0, 0)).expect("avcC");
    assert_eq!(config.nal_length_size, 4);
    let prefixed = vec![0, 0, 0, 2, 0x65, 0xAA];
    let mut packets = avi_packets(4);
    let with_params = packets.convert(prefixed.clone()).unwrap().unwrap();
    assert!(with_params.starts_with(&config.parameter_sets_annexb) && with_params.ends_with(&[0, 0, 0, 1, 0x65, 0xAA]));
    assert_eq!(packets.convert(prefixed.clone()).unwrap().unwrap(), [0, 0, 0, 1, 0x65, 0xAA]);
    packets.restart();
    assert_eq!(packets.convert(prefixed).unwrap().unwrap(), with_params, "jeux de parametres redonnes apres un saut");

    // Longueur 0x000001xx : ressemble a un code de depart, mais c'est bien une longueur, meme en premier paquet.
    let mut long = vec![0, 0, 1, 0x10];
    long.extend_from_slice(&[0x41; 0x110]);
    let converted = avi_packets(4).convert(long).unwrap().unwrap();
    let nal = &converted[config.parameter_sets_annexb.len()..];
    assert_eq!(nal[..5], [0, 0, 0, 1, 0x41]);
    assert_eq!(nal.len(), 4 + 0x110);

    for annexb in [vec![0, 0, 0, 1, 0x65, 0xAA, 0xBB], vec![0, 0, 1, 0x65, 0xAA, 0xBB]] {
        assert_eq!(avi_packets(4).convert(annexb.clone()).unwrap().unwrap(), annexb);
    }
    assert_eq!(avi_packets(4).convert(vec![0x7F, 0xFF, 0xFF, 0xFF, 1]).unwrap(), None, "jamais donne au decodeur");
}

#[test]
fn given_an_avi_known_as_annexb_when_a_packet_looks_like_lengths_or_is_damaged_then_it_is_left_unchanged() {
    let mut packets = avi_packets(4);
    let first = vec![0, 0, 0, 1, 0x65, 0xAA, 0xBB];
    assert_eq!(packets.convert(first.clone()).unwrap().unwrap(), first);
    packets.restart();
    // 325 octets : `00 00 01 41` est aussi la longueur exacte du reste (321).
    let mut ambiguous = vec![0, 0, 1, 0x41];
    ambiguous.resize(325, 0xAA);
    for packet in [ambiguous, vec![0x7F; 40]] {
        assert_eq!(packets.convert(packet.clone()).unwrap().unwrap(), packet);
    }
}

#[test]
fn given_an_avi_known_as_length_prefixed_when_a_packet_is_damaged_then_it_is_skipped_and_the_next_one_converted() {
    let good = vec![0, 0, 0, 2, 0x65, 0xAA];
    let mut packets = avi_packets(4);
    let with_params = packets.convert(good.clone()).unwrap().unwrap();
    for damaged in [vec![0x7F; 40], vec![0; 40], vec![0, 0, 0, 1, 0x41, 0xAA, 0xBB], vec![0, 0, 1, 0x41, 0xAA, 0xBB]] {
        assert_eq!(packets.convert(damaged.clone()).unwrap(), None);
        assert_eq!(packets.convert(good.clone()).unwrap().unwrap(), [0, 0, 0, 1, 0x65, 0xAA]);
        // Abime juste apres un saut : les jeux de parametres attendent le paquet suivant.
        packets.restart();
        assert_eq!(packets.convert(damaged).unwrap(), None);
        assert_eq!(packets.convert(good.clone()).unwrap().unwrap(), with_params);
    }
}

#[test]
fn given_a_damaged_first_packet_when_skipped_then_the_next_one_decides_the_layout() {
    for damaged in [vec![0x7F; 40], vec![0; 40]] {
        let mut lengths = avi_packets(4);
        assert_eq!(lengths.convert(damaged.clone()).unwrap(), None);
        assert!(lengths.convert(vec![0, 0, 0, 2, 0x65, 0xAA]).unwrap().unwrap().ends_with(&[0, 0, 0, 1, 0x65, 0xAA]));

        let mut annexb = avi_packets(4);
        let packet = vec![0, 0, 0, 1, 0x65, 0xAA, 0xBB];
        assert_eq!(annexb.convert(damaged.clone()).unwrap(), None);
        assert_eq!(annexb.convert(packet.clone()).unwrap().unwrap(), packet);
        assert_eq!(annexb.convert(damaged.clone()).unwrap().unwrap(), damaged, "format fixe : plus rien n'est saute");
    }
}

#[test]
fn given_a_packet_over_the_limit_when_converted_then_the_error_is_raised_and_never_skipped() {
    let mut packets = avi_packets(4);
    let too_large = vec![0x7F; utsushi_ipc::packet::MAX_VIDEO_PACKET_LEN + 1];
    assert_eq!(packets.convert(too_large.clone()).unwrap_err().code, ErrorCode::LimitExceeded);
    packets.convert(vec![0, 0, 0, 2, 0x65, 0xAA]).unwrap();
    assert_eq!(packets.convert(too_large).unwrap_err().code, ErrorCode::LimitExceeded);
}

#[test]
fn given_lengths_of_one_or_two_bytes_when_the_first_packet_is_read_then_both_layouts_are_recognized() {
    for (size, prefixed) in [(1, vec![2, 0x65, 0xAA]), (2, vec![0, 2, 0x65, 0xAA])] {
        let converted = avi_packets(size).convert(prefixed).unwrap().unwrap();
        assert!(converted.ends_with(&[0, 0, 0, 1, 0x65, 0xAA]), "longueurs de {size}");
        // Lus comme des longueurs de 1 octet, ces deux paquets seraient aussi une suite valide (0, 0, [0,] 1 puis 2).
        for annexb in [vec![0, 0, 0, 1, 0x65, 2, 0xAA, 0xBB], vec![0, 0, 1, 0x65, 2, 0xAA, 0xBB]] {
            assert_eq!(
                avi_packets(size).convert(annexb.clone()).unwrap().unwrap(),
                annexb,
                "Annex B, longueurs de {size}"
            );
        }
    }
}

#[test]
fn cf6_4_given_excluded_mpeg4_part2_fourccs_when_checked_then_refused() {
    for fourcc in [b"DIVX", b"divx", b"DX50", b"XVID", b"xvid", b"MP4V", b"FMP4", b"3IV2", b"MP43"] {
        let guid = fourcc_guid(*fourcc);
        assert!(is_excluded_video_subtype(&guid), "FourCC {:?} doit etre refuse", fourcc);
    }
    for allowed in [b"H264", b"AVC1", b"HEVC", b"NV12"] {
        let guid = fourcc_guid(*allowed);
        assert!(!is_excluded_video_subtype(&guid), "FourCC {:?} ne doit pas etre exclu", allowed);
    }
}

struct TempCanonDir {
    root: PathBuf,
    junctions: Vec<PathBuf>,
}

impl TempCanonDir {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("creation dossier temporaire");
        Self { root, junctions: Vec::new() }
    }

    fn create_file(&self, rel: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("creation sous-dossier temporaire");
        }
        fs::write(&path, b"ZZ-TEST").expect("ecriture fichier temporaire");
        path
    }

    fn create_junction(&mut self, name: &str, target: &Path) -> PathBuf {
        let link = self.root.join(name);
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(target)
            .output()
            .expect("execution mklink /J");
        assert!(
            output.status.success(),
            "mklink /J doit reussir sans privilege administrateur pour {}",
            link.display()
        );
        self.junctions.push(link.clone());
        link
    }
}

impl Drop for TempCanonDir {
    fn drop(&mut self) {
        // Supprimer d'abord les points de jonction (sans jamais suivre leur cible) avant le nettoyage.
        for junc in &self.junctions {
            let _ = fs::remove_dir(junc);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn cf6_5_given_real_temp_files_case_variants_and_junction_when_checked_then_canonical_validation_enforced() {
    let mut tmp = TempCanonDir::new("ZZ-TEST-cf6-5-canon");

    // 1. Vrais fichiers crees sur disque dans un dossier temporaire : tous refuses.
    let rogue_ax = tmp.create_file("LAVVideo.ax");
    let fake_sys32_dll = tmp.create_file(r"evil\windows\system32\msmpeg2vdec.dll");
    let _sub = tmp.create_file(r"sub\placeholder.txt");
    let traversal_fake = tmp.root.join(r"sub\..\evil\windows\system32\msmpeg2vdec.dll");

    assert!(!is_allowed_system_h264_dll(&rogue_ax));
    assert!(!is_allowed_system_h264_dll(&fake_sys32_dll));
    assert!(!is_allowed_system_h264_dll(&traversal_fake));

    // 2. Variantes de casse et traversee resolvant vers le vrai System32\msmpeg2vdec.dll : acceptees.
    let real_dll = Path::new(r"C:\Windows\System32\msmpeg2vdec.dll");
    assert!(real_dll.is_file(), "msmpeg2vdec.dll attendu dans System32");
    assert!(is_allowed_system_h264_dll(real_dll));
    assert!(is_allowed_system_h264_dll(Path::new(r"c:\WINDOWS\system32\MSMPEG2VDEC.DLL")));
    assert!(is_allowed_system_h264_dll(Path::new(r"C:\Windows\System32\..\System32\msmpeg2vdec.dll")));

    // 3. Jonctions NTFS (mklink /J sans admin) : une jonction vers System32 se canonicalise vers le
    //    vrai msmpeg2vdec.dll (acceptee), une jonction vers un faux dossier reste refusee.
    let junc_real = tmp.create_junction("junc-sys32", Path::new(r"C:\Windows\System32"));
    assert!(is_allowed_system_h264_dll(&junc_real.join("msmpeg2vdec.dll")));
    assert!(is_allowed_system_h264_dll(&junc_real.join("MSMPEG2VDEC.DLL")));

    let junc_evil = tmp.create_junction("junc-evil", &tmp.root.join(r"evil\windows\system32"));
    assert!(!is_allowed_system_h264_dll(&junc_evil.join("msmpeg2vdec.dll")));
}

#[test]
fn cf6_5_given_priority_third_party_mft_when_opening_then_skipped_and_never_activated() {
    let rogue_clsid = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    let vendor_clsid = GUID::from_u128(0x22222222_3333_4444_5555_666666666666);

    let rogue_activated = Arc::new(AtomicBool::new(false));
    let vendor_activated = Arc::new(AtomicBool::new(false));
    let ms_activated = Arc::new(AtomicBool::new(false));

    // Candidat tiers en position 0 (priorite maximale) + MFT constructeur en position 1 + Microsoft en position 2.
    let candidates = vec![
        (
            MftIdentity { clsid: Some(rogue_clsid), ..Default::default() },
            "LAV Video Decoder".to_string(),
            Arc::clone(&rogue_activated),
        ),
        (
            MftIdentity { clsid: Some(vendor_clsid), ..Default::default() },
            "Vendor H264 Decoder MFT".to_string(),
            Arc::clone(&vendor_activated),
        ),
        (
            MftIdentity { clsid: Some(ALLOWED_H264_MFT_CLSID), ..Default::default() },
            ALLOWED_H264_MFT.to_string(),
            Arc::clone(&ms_activated),
        ),
    ];

    let chosen = open_first_matching_mft(Codec::H264, candidates, |_id, name, flag| {
        flag.store(true, Ordering::SeqCst);
        Ok(name.to_string())
    })
    .expect("la MFT Microsoft doit etre selectionnee apres saut des MFT tierces");

    assert_eq!(chosen, ALLOWED_H264_MFT);
    assert!(!rogue_activated.load(Ordering::SeqCst), "la MFT tierce prioritaire ne doit jamais etre activee");
    assert!(!vendor_activated.load(Ordering::SeqCst), "la MFT constructeur ne doit jamais etre activee");
    assert!(ms_activated.load(Ordering::SeqCst), "la MFT Microsoft autorisee doit etre activee");

    // Cas sans aucune MFT autorisee : aucune activation et refus SystemExtensionMissing.
    let only_rogue_activated = Arc::new(AtomicBool::new(false));
    let only_rogue = vec![(
        MftIdentity { clsid: Some(rogue_clsid), ..Default::default() },
        "LAV Video Decoder".to_string(),
        Arc::clone(&only_rogue_activated),
    )];
    let err = open_first_matching_mft(Codec::H264, only_rogue, |_id, _name, flag| {
        flag.store(true, Ordering::SeqCst);
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::SystemExtensionMissing);
    assert!(!only_rogue_activated.load(Ordering::SeqCst), "aucune MFT tierce ne doit etre activee");
}

// --- Tests locaux GPU (AppContainer D10) : CF6-1, CF6-3, CF6-4, CF6-5 -----------------------------

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_1_cf6_5_given_h264_avi_when_decoded_in_confined_child_then_gpu_frames_seek_and_zero_handle_leak() {
    // 1. Generer un MP4 H.264 synthetique et remuxer ses paquets Annex B dans un vrai AVI.
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 60);
    let mp4_path = video(spec);
    let mp4_file = File::open(&mp4_path).expect("ouverture mp4 de synthese");
    let mut demux = MovDemuxer::open(mp4_file).expect("demux mp4");
    let track = demux.track().clone();
    let config = parse_avcc(&track.codec_private).expect("parse avcC");
    let mut frames = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("paquet mp4") {
        let annexb = packet_to_annexb(&config, &pkt.data, pkt.keyframe).expect("conversion avcC -> Annex B");
        frames.push((annexb, pkt.keyframe));
    }
    assert!(!frames.is_empty(), "au moins une image H.264 attendue");

    let avi_bytes = mux_avi(spec.width, spec.height, spec.fps, b"H264", &frames);
    let avi_path = temp_avi_path("ZZ-TEST-clip");
    fs::write(&avi_path, &avi_bytes).expect("ecriture ZZ-TEST-clip.avi");

    {
        let mut player = Player::open(&avi_path, default_luid(), 0, quick());
        let pool = player.expect_pool();
        assert_eq!((pool.width, pool.height), (spec.width, spec.height));
        assert_eq!(pool.handles.len(), 5);
        assert!(
            pool.decoder.contains(ALLOWED_H264_MFT),
            "le decodage AVI doit passer par MftDecoder ({ALLOWED_H264_MFT}), recu: {}",
            pool.decoder
        );

        let mut count = 0usize;
        let mut last_pts = i64::MIN;
        loop {
            match player.step() {
                Step::Frame { epoch, slot, fence_val, pts_us } => {
                    assert!(pts_us >= last_pts, "PTS non monotone : {pts_us} < {last_pts}");
                    last_pts = pts_us;
                    count += 1;
                    player.release(epoch, slot, fence_val);
                }
                Step::Eos { .. } => break,
                other => panic!("lecture AVI interrompue : {other:?}"),
            }
        }
        assert!(count >= 30, "trop peu d'images decodees dans l'AVI : {count}");

        // Seek precis a 1 s / 0.5 s + verification de l'absence de fuite de poignees dans le fils confine.
        // Echauffement sur 5 cycles (cycle 0 reouvre apres EOS, cycles 1..5 chauffent `seek_in_place`),
        // puis 40 seeks mesures avec budget fixe (+8, meme principe que `SEEK_HANDLE_BUDGET` dans
        // `decodage.rs`) pour absorber les allocations paresseuses uniques du threadpool Windows
        // (`Semaphore`, `Timer`, `WaitCompletionPacket` dans `utsushi-decode`) tout en rejetant toute
        // fuite lineaire par seek (+1/seek donnerait >= +40 > 8).
        const WARMUP_SEEKS: u32 = 5;
        const MEASURED_SEEKS: u32 = 40;
        const AVI_SEEK_HANDLE_BUDGET: u32 = 8;

        let child_pid = player.child.pid();
        let mut handles_before = 0u32;
        for (cycle, epoch_target) in (0..(WARMUP_SEEKS + MEASURED_SEEKS)).zip(2u32..) {
            let target_us = if cycle % 2 == 0 { 1_000_000 } else { 500_000 };
            player.seek(target_us).expect("seek AVI");
            let mut seek_pts = None;
            loop {
                match player.step() {
                    Step::Frame { epoch, slot, fence_val, pts_us } if epoch == epoch_target => {
                        seek_pts = Some(pts_us);
                        player.release(epoch, slot, fence_val);
                        break;
                    }
                    Step::Frame { epoch, slot, fence_val, .. } => player.release(epoch, slot, fence_val),
                    Step::Eos { epoch } if epoch == epoch_target => break,
                    Step::Eos { .. } => {}
                    other => panic!("seek AVI interrompu : {other:?}"),
                }
            }
            let pts = seek_pts.expect("image attendue apres Seek AVI");
            assert!(pts >= target_us, "PTS apres seek precis doit etre >= {target_us} : {pts}");
            if cycle == WARMUP_SEEKS - 1 {
                handles_before = ProcessStats::of(child_pid).handles;
            }
        }
        // Laisser jusqu'a 200 ms au nettoyage asynchrone WDDM/DXVA des poignees transitoires.
        let mut handles_after = ProcessStats::of(child_pid).handles;
        for _ in 0..20 {
            if handles_after <= handles_before + AVI_SEEK_HANDLE_BUDGET {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            handles_after = ProcessStats::of(child_pid).handles;
        }
        assert!(
            handles_after <= handles_before + AVI_SEEK_HANDLE_BUDGET,
            "fuite de poignees dans utsushi-decode sur {MEASURED_SEEKS} seeks AVI : debut={handles_before}, fin={handles_after}, budget=+{AVI_SEEK_HANDLE_BUDGET}"
        );
    }
    let _ = fs::remove_file(&avi_path);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_4_given_divx_avi_when_opened_in_confined_child_then_unsupported_format_without_crash() {
    let avi_bytes = mux_avi(320, 240, 25, b"DIVX", &[(vec![0u8; 64], true)]);
    let avi_path = temp_avi_path("ZZ-TEST-divx");
    fs::write(&avi_path, &avi_bytes).expect("ecriture ZZ-TEST-divx.avi");

    let outcome = run_to_outcome(&avi_path, default_luid(), quick());
    let _ = fs::remove_file(&avi_path);
    assert_eq!(outcome, Outcome::Reported(ErrorCode::UnsupportedFormat), "DivX doit renvoyer UnsupportedFormat");
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_3_given_corrupt_avi_when_opened_in_confined_child_then_typed_error_without_crash() {
    let avi_path = temp_avi_path("ZZ-TEST-corrompu");
    let mut f = File::create(&avi_path).expect("creation ZZ-TEST-corrompu.avi");
    f.write_all(b"RIFF\xFF\x00\x00\x00AVI LIST\x80\x00\x00\x00hdrl").expect("ecriture");
    drop(f);

    let outcome = run_to_outcome(&avi_path, default_luid(), quick());
    let _ = fs::remove_file(&avi_path);
    assert_eq!(
        outcome,
        Outcome::Reported(ErrorCode::CorruptMedia),
        "AVI corrompu doit renvoyer CorruptMedia : {outcome:?}"
    );
}

#[implement(IClassFactory)]
struct FakePriorityH264Factory {
    activations: Arc<AtomicUsize>,
}

impl IClassFactory_Impl for FakePriorityH264Factory_Impl {
    fn CreateInstance(
        &self,
        _punkouter: windows::core::Ref<'_, IUnknown>,
        _riid: *const GUID,
        ppvobject: *mut *mut std::ffi::c_void,
    ) -> windows::core::Result<()> {
        self.activations.fetch_add(1, Ordering::SeqCst);
        if !ppvobject.is_null() {
            // SAFETY : pointeur de sortie COM valide fourni par l'appelant.
            unsafe { *ppvobject = std::ptr::null_mut() };
        }
        Err(CLASS_E_CLASSNOTAVAILABLE.into())
    }

    fn LockServer(&self, _flock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

struct LocalMftGuard(IClassFactory);

impl Drop for LocalMftGuard {
    fn drop(&mut self) {
        // SAFETY : desenregistre la fabrique locale enregistree pour ce test.
        unsafe {
            let _ = MFTUnregisterLocal(&self.0);
        }
    }
}

fn synth_h264_avi(name: &str) -> (PathBuf, Spec) {
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 60);
    let mp4_path = video(spec);
    let mp4_file = File::open(&mp4_path).expect("ouverture mp4 de synthese");
    let mut demux = MovDemuxer::open(mp4_file).expect("demux mp4");
    let track = demux.track().clone();
    let config = parse_avcc(&track.codec_private).expect("parse avcC");
    let mut frames = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("paquet mp4") {
        let annexb = packet_to_annexb(&config, &pkt.data, pkt.keyframe).expect("conversion avcC -> Annex B");
        frames.push((annexb, pkt.keyframe));
    }
    assert!(!frames.is_empty(), "au moins une image H.264 attendue");
    let avi_bytes = mux_avi(spec.width, spec.height, spec.fps, b"H264", &frames);
    let avi_path = temp_avi_path(name);
    fs::write(&avi_path, &avi_bytes).expect("ecriture avi de test");
    (avi_path, spec)
}

/// Images lues jusqu'a la fin du flux.
fn count_to_end(source: &mut Source, gpu: &Gpu) -> usize {
    let mut frames = 0usize;
    loop {
        match source.read_next(gpu).expect("read_next AVI") {
            Next::Frame(_) => frames += 1,
            Next::Gap => {}
            Next::EndOfStream => return frames,
        }
    }
}

/// Un paquet abime au milieu d'un AVI copie d'un MP4 : une image de moins, la lecture va jusqu'a la fin.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_an_avi_copied_from_an_mp4_when_one_packet_is_damaged_then_the_others_are_read_until_the_end() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 60);
    let mut demux = MovDemuxer::open(File::open(video(spec)).expect("ouverture mp4 de synthese")).expect("demux mp4");
    let avcc = demux.track().codec_private.clone();
    let mut packets = Vec::new();
    while let Some(pkt) = demux.next_packet().expect("paquet mp4") {
        packets.push((pkt.data.to_vec(), pkt.keyframe));
    }
    let damaged = packets.iter().enumerate().skip(20).find(|(_, (_, key))| !key).map(|(i, _)| i).expect("image P");
    packets[damaged].0.fill(0x7F);
    let path = temp_avi_path("ZZ-TEST-paquet-abime");
    fs::write(&path, mux_avi_with_private(spec.width, spec.height, spec.fps, b"avc1", &avcc, &packets)).expect("avi");
    let owned = OwnedFile::new(HANDLE(File::open(&path).expect("ouverture avi").into_raw_handle()));
    let mut source = Source::open(&owned, &gpu, 0).expect("Source::open AVI");
    assert_eq!(count_to_end(&mut source, &gpu), packets.len() - 1);
    drop(source);
    drop(owned);
    let _ = fs::remove_file(&path);
}

/// `ffmpeg -c copy` d'un MP4 vers un AVI garde l'`avcC` (dans `strf`) et les paquets prefixes par leur longueur.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_an_avi_copied_from_an_mp4_when_read_then_every_image_until_the_end_and_after_a_seek() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 60);
    let mut demux = MovDemuxer::open(File::open(video(spec)).expect("ouverture mp4 de synthese")).expect("demux mp4");
    let avcc = demux.track().codec_private.clone();
    let config = parse_avcc(&avcc).expect("parse avcC");
    let (mut prefixed, mut annexb) = (Vec::new(), Vec::new());
    while let Some(pkt) = demux.next_packet().expect("paquet mp4") {
        annexb.push((packet_to_annexb(&config, &pkt.data, pkt.keyframe).expect("Annex B"), pkt.keyframe));
        prefixed.push((pkt.data.to_vec(), pkt.keyframe));
    }
    // Le second cas porte un `avcC` mais des paquets deja en Annex B : lisible avant, il doit le rester.
    for (name, packets) in [("ZZ-TEST-copie-mp4", &prefixed), ("ZZ-TEST-avcc-annexb", &annexb)] {
        let avi = mux_avi_with_private(spec.width, spec.height, spec.fps, b"avc1", &avcc, packets);
        let path = temp_avi_path(name);
        fs::write(&path, avi).expect("ecriture avi de test");
        let owned = OwnedFile::new(HANDLE(File::open(&path).expect("ouverture avi").into_raw_handle()));
        let mut source = Source::open(&owned, &gpu, 0).expect("Source::open AVI");
        assert_eq!(count_to_end(&mut source, &gpu), packets.len(), "{name} : toutes les images");
        source.seek_in_place(&gpu, 1_000_000).expect("seek");
        assert!(count_to_end(&mut source, &gpu) > 0, "{name} : des images apres un saut");
        drop(source);
        // Saut apres la fin, reprise : la source est rouverte ailleurs qu'au debut, le format y est reconnu de nouveau.
        let mut source = Source::open(&owned, &gpu, 1_500_000).expect("ouverture au milieu");
        assert!(count_to_end(&mut source, &gpu) > 0, "{name} : des images depuis le milieu");
        drop(source);
        drop(owned);
        let _ = fs::remove_file(&path);
    }
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_5_given_local_priority_fake_h264_mft_when_opening_avi_then_never_activated_and_playback_succeeds() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");

    let activations = Arc::new(AtomicUsize::new(0));
    let before_enum = enumerate_mft_descriptors(Codec::H264).expect("MFTEnumEx H.264 avant MFTRegisterLocal");
    let factory: IClassFactory = FakePriorityH264Factory { activations: Arc::clone(&activations) }.into();
    let input_types = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 }];
    let output_types = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 }];
    // SAFETY : enregistrement MFT local au processus uniquement (aucune ecriture registre), retire dans Drop.
    unsafe {
        MFTRegisterLocal(
            &factory,
            &MFT_CATEGORY_VIDEO_DECODER,
            w!("ZZ-TEST Fake Priority H264 Decoder"),
            MFT_ENUM_FLAG_SYNCMFT.0 as u32,
            Some(&input_types),
            Some(&output_types),
        )
        .expect("MFTRegisterLocal");
    }
    let _guard = LocalMftGuard(factory);

    // 0. Prouve l'hypothese du test : la fabrique locale factice apparait bien en position 0 de MFTEnumEx H.264
    // (devant la liste precedente et sans CLSID systeme, Windows omettant MFT_FRIENDLY_NAME sur MFTRegisterLocal).
    let after_enum = enumerate_mft_descriptors(Codec::H264).expect("MFTEnumEx H.264 apres MFTRegisterLocal");
    assert_eq!(
        after_enum.len(),
        before_enum.len() + 1,
        "MFTRegisterLocal doit ajouter exactement 1 candidat H.264 dans MFTEnumEx (avant={}, apres={})",
        before_enum.len(),
        after_enum.len()
    );
    assert!(
        after_enum[0].identity.clsid.is_none()
            && (after_enum[0].friendly_name == "ZZ-TEST Fake Priority H264 Decoder"
                || after_enum[0].friendly_name.is_empty()),
        "la MFT locale factice doit apparaitre en position 0 de MFTEnumEx, recu: {:?}",
        after_enum[0]
    );
    assert_eq!(
        &after_enum[1..],
        before_enum.as_slice(),
        "la MFT locale factice doit decaler les MFT H.264 existantes a partir de la position 1"
    );
    assert_eq!(activations.load(Ordering::SeqCst), 0, "MFTEnumEx seul ne doit pas activer la MFT locale");

    // 1. Verifie que MftDecoder H.264 charge directement System32\msmpeg2vdec.dll sans activer la MFT locale.
    let direct = MftDecoder::open(&gpu, Codec::H264, 320, 240).expect("MftDecoder H.264 direct");
    assert!(
        direct.loaded_direct_h264_module_path().is_some_and(is_allowed_system_h264_dll),
        "MftDecoder H.264 doit charger directement System32\\msmpeg2vdec.dll : {:?}",
        direct.loaded_direct_h264_module_path()
    );
    assert_eq!(activations.load(Ordering::SeqCst), 0, "la MFT locale ne doit pas etre activee par MftDecoder");
    drop(direct);

    // 2. Ouvre un vrai AVI via Source::open, lit des images et fait un seek sur place : compteur toujours a 0.
    let (avi_path, _spec) = synth_h264_avi("ZZ-TEST-local-mft");
    let file = File::open(&avi_path).expect("ouverture avi");
    let owned = Arc::new(OwnedFile::new(HANDLE(file.into_raw_handle())));
    let mut source = Source::open(&owned, &gpu, 0).expect("Source::open AVI");
    assert!(
        source.info().decoder.contains(ALLOWED_H264_MFT),
        "le decodeur AVI doit etre {ALLOWED_H264_MFT}, recu: {}",
        source.info().decoder
    );

    let mut decoded = 0usize;
    for _ in 0..10 {
        match source.read_next(&gpu).expect("read_next AVI") {
            Next::Frame(_) => decoded += 1,
            Next::Gap => {}
            Next::EndOfStream => break,
        }
    }
    assert!(decoded >= 5, "la lecture AVI doit reussir malgre la MFT locale (decoded={decoded})");
    source.seek_in_place(&gpu, 500_000).expect("seek_in_place AVI");
    assert_eq!(
        activations.load(Ordering::SeqCst),
        0,
        "la MFT locale prioritaire ne doit jamais etre activee pendant l'ouverture, la lecture ni le seek AVI"
    );
    drop(source);
    drop(owned);
    let _ = fs::remove_file(&avi_path);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_5_given_frame_from_avi_source_when_source_dropped_before_frame_then_frame_drop_succeeds() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let (avi_path, _spec) = synth_h264_avi("ZZ-TEST-frame-outlives-source");
    let file = File::open(&avi_path).expect("ouverture avi");
    let owned = Arc::new(OwnedFile::new(HANDLE(file.into_raw_handle())));
    let mut source = Source::open(&owned, &gpu, 0).expect("Source::open AVI");
    let region = source.info().display;

    let mut kept_frame = None;
    for _ in 0..10 {
        match source.read_next(&gpu).expect("read_next AVI") {
            Next::Frame(frame) => {
                kept_frame = Some(frame);
                break;
            }
            Next::Gap => {}
            Next::EndOfStream => break,
        }
    }
    let kept_frame = kept_frame.expect("au moins une image AVI attendue");

    // Detruit la source (et son MftDecoder) alors que l'image issue de sa DLL est encore vivante.
    drop(source);
    drop(owned);

    // L'image reste exploitable tant que `kept_frame` vit, puis sa liberation (Release texture et IMFSample avant
    // FreeLibrary) ne plante pas.
    let pool = gpu.create_pool(region.width, region.height, 1).expect("pool D3D11");
    kept_frame.copy_to(&gpu, &pool, 0, region, 1).expect("copy_to valide apres drop(source)");
    drop(kept_frame);

    let _ = fs::remove_file(&avi_path);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf6_3_given_short_header_file_when_opened_with_source_then_corrupt_media_before_nv12() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");

    let short_path = temp_avi_path("ZZ-TEST-short-header");
    fs::write(&short_path, b"RIFF\x04\x00").expect("ecriture fichier court");
    let file = File::open(&short_path).expect("ouverture fichier court");
    let owned = Arc::new(OwnedFile::new(HANDLE(file.into_raw_handle())));
    let err = match Source::open(&owned, &gpu, 0) {
        Ok(_) => panic!("un fichier d'en-tete court doit echouer"),
        Err(err) => err,
    };
    drop(owned);
    let _ = fs::remove_file(&short_path);
    assert_eq!(err.code, ErrorCode::CorruptMedia, "attendu CorruptMedia sur en-tete court, recu: {err}");
    assert_eq!(err.at, "short file header", "l'echec doit survenir a la detection d'en-tete avant NV12 : {err}");
}
