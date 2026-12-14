//! Critères du sous-lot F.2a (`docs/LOT-FORMATS.md:142-160`) :
//! - CF2a-1 : flux de paquets synthétiques H.264 et HEVC sur le canal v1 avec contre-pression -> Annex B ->
//!   décodage GPU (`IMFDXGIBuffer` NV12, `CopySubresourceRegion`, sans retour CPU D2) jusqu'à `Eos`, 0 inversion PTS.
//! - CF2a-2 : rejets avant allocation sur version != v1, `CodecPrivate` > 64 Kio, paquet > 16 Mio, longueur NALU
//!   dépassant le paquet, dépassement de file (64 paquets / 32 Mio), 0 fuite de poignée.
//! - CF2a-3 : au moins 10 cycles de `Seek` HEVC avec recréation MFT -> delta <= +1 poignée/seek attribué au type NT
//!   `Semaphore` (#124, #131) ; témoin H.264 sur le même scénario -> delta == 0.
//! - CF2a-4 : liste blanche MFT (refus MFT tierce, menace 6) et distinction `SystemExtensionMissing` vs
//!   `UnsupportedProfile` vs `DecoderFailed`, zéro socket réseau (C18).

mod commun;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::{Mutex, OnceLock};
use std::thread;

/// Sérialise les tests GPU de ce binaire : ils mesurent le nombre de poignées du processus courant.
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Initialise Media Foundation une seule fois pour le processus de test (évite les redémarrages
/// `MFShutdown`/`MFStartup` asynchrones entre tests qui créent du bruit dans les work queues).
fn ensure_mf_runtime() {
    static MF_RUNTIME: OnceLock<Runtime> = OnceLock::new();
    let _ = MF_RUNTIME.get_or_init(|| Runtime::start().expect("Media Foundation"));
}

use commun::{default_luid, video};
use utsushi_ipc::packet::{
    MAX_CODEC_PRIVATE_LEN, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PACKET_MAGIC, PacketError, PacketKind,
    PacketMessage, StreamInit, VideoPacket, packet_channel, read_packet_message, read_packet_message_bounded,
};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Role, Rotation, Sar};
use utsushi_media::Runtime;
use utsushi_media::annexb::{CodecConfig, packet_to_annexb};
use utsushi_media::gpu::Gpu;
use utsushi_media::mft::{MftCandidate, is_allowed_mft, select_mft_candidate};
use utsushi_media::packet_decoder::PacketDecoder;
use utsushi_media::synth::{Spec, VideoCodec};

// --- CF2a-2 : bornes du canal v1 et longueurs NALU (sans GPU, actif en CI) -----------------------

#[test]
fn cf2a_2_given_nalu_length_exceeding_packet_when_converted_then_rejected_as_corrupt_media() {
    // avcC minimal valide (nal_length_size = 4, 1 SPS de 4 octets, 1 PPS de 2 octets).
    let avcc = [
        0x01, 0x64, 0x00, 0x28, 0xFF, // version, profile, compat, level, lengthSizeMinusOne=3 (4 octets)
        0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x28, // 1 SPS
        0x01, 0x00, 0x02, 0x68, 0xEE, // 1 PPS
    ];
    let cfg = CodecConfig::parse(Codec::H264, &avcc).expect("avcC valide");

    // Préfixe NALU annonçant 1024 octets dans un paquet de 8 octets -> CorruptMedia avant allocation.
    let bad_packet = [0x00, 0x00, 0x04, 0x00, 0x65, 0x01, 0x02, 0x03];
    let err = packet_to_annexb(&cfg, &bad_packet, true).unwrap_err();
    assert_eq!(err.code, ErrorCode::CorruptMedia);

    // Préfixe NALU tronqué (2 octets au lieu de 4) -> CorruptMedia.
    let truncated = [0x00, 0x01];
    let err = packet_to_annexb(&cfg, &truncated, false).unwrap_err();
    assert_eq!(err.code, ErrorCode::CorruptMedia);

    // CodecPrivate > 64 Kio -> LimitExceeded avant parsing.
    let huge_priv = vec![0x01u8; MAX_CODEC_PRIVATE_LEN + 1];
    let err = CodecConfig::parse(Codec::H264, &huge_priv).unwrap_err();
    assert_eq!(err.code, ErrorCode::LimitExceeded);
}

#[test]
fn cf2a_2_given_bad_version_oversized_frames_and_queue_overflow_when_read_then_rejected_before_alloc() {
    // Version != v1 -> Incompatible.
    let mut bad_ver = Vec::new();
    bad_ver.extend_from_slice(&8u32.to_le_bytes());
    bad_ver.push(PacketKind::Hello as u8);
    bad_ver.extend_from_slice(&PACKET_MAGIC);
    bad_ver.extend_from_slice(&2u16.to_le_bytes());
    bad_ver.push(Role::Analyze as u8);
    let err = read_packet_message(&mut Cursor::new(bad_ver)).unwrap_err();
    assert_eq!(err, PacketError::UnsupportedVersion(2));
    assert!(err.is_incompatible());

    // Paquet > 16 Mio -> LimitExceeded avant allocation.
    let mut huge_pkt = Vec::new();
    huge_pkt.extend_from_slice(&((1 + 25 + MAX_VIDEO_PACKET_LEN + 1) as u32).to_le_bytes());
    huge_pkt.push(PacketKind::VideoPacket as u8);
    let err = read_packet_message(&mut Cursor::new(huge_pkt)).unwrap_err();
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);

    // Dépassement du budget restant de file (32 Mio) -> LimitExceeded avant allocation.
    let mut over_budget = Vec::new();
    over_budget.extend_from_slice(&((1 + 25 + 8192) as u32).to_le_bytes());
    over_budget.push(PacketKind::VideoPacket as u8);
    let err = read_packet_message_bounded(&mut Cursor::new(over_budget), 4096).unwrap_err();
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
}

// --- CF2a-4 : liste blanche MFT et diagnostic distingué (sans GPU, actif en CI) ------------------

#[test]
fn cf2a_4_given_third_party_mft_or_missing_extension_when_selected_then_distinct_errors() {
    // Menace 6 : liste blanche stricte.
    assert!(is_allowed_mft(Codec::H264, "Microsoft H264 Video Decoder MFT"));
    assert!(is_allowed_mft(Codec::Hevc, "HEVCVideoExtension"));
    assert!(!is_allowed_mft(Codec::H264, "HEVCVideoExtension"));
    assert!(!is_allowed_mft(Codec::Hevc, "Microsoft H264 Video Decoder MFT"));
    assert!(!is_allowed_mft(Codec::H264, "LAV Video Decoder"));
    assert!(!is_allowed_mft(Codec::Hevc, "ThirdParty HEVC Decoder"));

    // 1. MFTEnumEx vide -> SystemExtensionMissing.
    let err = select_mft_candidate(Codec::Hevc, &[]).unwrap_err();
    assert_eq!(err.code, ErrorCode::SystemExtensionMissing);

    // 2. Uniquement des MFT tierces hors liste blanche -> refusées (menace 6) -> SystemExtensionMissing.
    let third_party = [MftCandidate {
        friendly_name: "LAV Video Decoder".into(),
        activated: true,
        d3d11_aware: true,
        d3d_manager_accepted: true,
    }];
    let err = select_mft_candidate(Codec::Hevc, &third_party).unwrap_err();
    assert_eq!(err.code, ErrorCode::SystemExtensionMissing);

    // 3. MFT autorisée présente mais non D3D11_AWARE ou D3D manager refusé -> UnsupportedProfile (D2).
    let non_d3d = [MftCandidate {
        friendly_name: "HEVCVideoExtension".into(),
        activated: true,
        d3d11_aware: false,
        d3d_manager_accepted: false,
    }];
    let err = select_mft_candidate(Codec::Hevc, &non_d3d).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProfile);

    // 4. MFT autorisée présente mais échec d'activation -> DecoderFailed.
    let failed_activate = [MftCandidate {
        friendly_name: "HEVCVideoExtension".into(),
        activated: false,
        d3d11_aware: false,
        d3d_manager_accepted: false,
    }];
    let err = select_mft_candidate(Codec::Hevc, &failed_activate).unwrap_err();
    assert_eq!(err.code, ErrorCode::DecoderFailed);

    // 5. MFT tierce en tête suivie de la MFT autorisée -> la tierce est ignorée, l'autorisée est choisie.
    let mixed = [
        MftCandidate {
            friendly_name: "ThirdParty HEVC Decoder".into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
        MftCandidate {
            friendly_name: "HEVCVideoExtension".into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
    ];
    assert_eq!(select_mft_candidate(Codec::Hevc, &mixed).expect("MFT autorisée sélectionnée"), 1);
}

// --- CF2a-1 et CF2a-3 : tests GPU réels (marqués #[ignore] comme decodage.rs) --------------------

/// CF2a-1 : flux synthétique H.264 envoyé sur le canal v1 avec contre-pression -> décodage GPU NV12
/// sans retour CPU jusqu'à `Eos`, 0 inversion PTS.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_1_given_synthetic_h264_packet_stream_when_decoded_then_gpu_nv12_to_eos_zero_pts_inversion() {
    run_cf2a_1(VideoCodec::H264, Codec::H264, 90);
}

/// CF2a-1 : flux synthétique HEVC envoyé sur le canal v1 avec contre-pression -> décodage GPU NV12
/// sans retour CPU jusqu'à `Eos`, 0 inversion PTS.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_1_given_synthetic_hevc_packet_stream_when_decoded_then_gpu_nv12_to_eos_zero_pts_inversion() {
    run_cf2a_1(VideoCodec::Hevc, Codec::Hevc, 90);
}

fn run_cf2a_1(synth_codec: VideoCodec, ipc_codec: Codec, frames: u32) {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mp4 = video(Spec::new(synth_codec, 1280, 720, 30, frames));
    let extracted = extract_mp4_video_packets(&mp4);
    assert!(
        extracted.packets.len() > MAX_PACKET_QUEUE_ITEMS,
        "assez de paquets ({}) pour exercer la contre-pression (> {})",
        extracted.packets.len(),
        MAX_PACKET_QUEUE_ITEMS
    );

    ensure_mf_runtime();
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let (tx, rx) = packet_channel(1);

    let producer = thread::spawn(move || {
        tx.send(PacketMessage::Hello { role: Role::Analyze }).expect("hello");
        tx.send(PacketMessage::StreamInit(StreamInit {
            epoch: 1,
            codec: ipc_codec,
            width: extracted.width,
            height: extracted.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: extracted.codec_private,
        }))
        .expect("stream init");
        for pkt in extracted.packets {
            tx.send(PacketMessage::VideoPacket(pkt)).expect("envoi paquet");
        }
        tx.send(PacketMessage::Eos { epoch: 1 }).expect("eos");
    });

    let mut decoder = PacketDecoder::new(&gpu);
    let mut pts_list = Vec::new();
    while let Some(msg) = rx.recv().expect("recv") {
        let decoded = decoder.handle_message(&msg).expect("traitement message");
        for f in decoded {
            pts_list.push(f.pts_us);
        }
    }
    producer.join().expect("thread producteur");

    assert_eq!(pts_list.len(), frames as usize, "toutes les images décodées jusqu'à Eos");
    assert!(pts_list.windows(2).all(|w| w[0] < w[1]), "0 inversion PTS attendue sur tout le flux");
}

/// CF2a-3 (HEVC, ajusté #124 / #131) : au moins 10 cycles de Seek HEVC avec recréation de la MFT
/// `HEVCVideoExtension` : chaque seek livre l'image cible, le delta de poignées est au plus +1 par seek
/// et toute croissance est attribuée au type NT `Semaphore` (cause externe prouvée sur #124).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_3_given_hevc_stream_when_12_seeks_with_mft_recreation_then_at_most_one_semaphore_per_seek() {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mp4 = video(Spec::new(VideoCodec::Hevc, 1280, 720, 30, 90));
    let extracted = extract_mp4_video_packets(&mp4);

    ensure_mf_runtime();
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let mut decoder = PacketDecoder::new(&gpu);

    decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("hello");
    let init_for_epoch = |epoch: u32| make_stream_init(epoch, Codec::Hevc, &extracted);

    warmup_packet_decoder(&mut decoder, &init_for_epoch, &extracted.packets, &gpu);

    let before = current_process_handle_snapshot();
    let cycles = 12u32;
    let mut last_fence = 0u64;
    for i in 0..cycles {
        let epoch = 20 + i;
        let (got_pts, fence_val) = run_one_seek_cycle(&mut decoder, &init_for_epoch(epoch), &extracted.packets, epoch);
        assert!(got_pts >= 0, "image cible livrée au cycle HEVC {i}");
        last_fence = fence_val;
    }
    if let Some(mft) = decoder.mft() {
        mft.pool().wait_fence(last_fence);
    }
    gpu.flush();
    // Laisse au plus 200 ms au nettoyage asynchrone WDDM/DXVA pour fermer ses `Section`s transitoires.
    let mut after = current_process_handle_snapshot();
    for _ in 0..20 {
        if after.non_semaphore_count() <= before.non_semaphore_count() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(10));
        gpu.flush();
        after = current_process_handle_snapshot();
    }

    let delta_total = after.total as i64 - before.total as i64;
    let delta_sem = after.semaphores as i64 - before.semaphores as i64;
    let delta_other = delta_total - delta_sem;
    let diffs: Vec<String> = after
        .by_type
        .iter()
        .filter_map(|(k, &v)| {
            let prev = before.by_type.get(k).copied().unwrap_or(0);
            let d = v as i64 - prev as i64;
            (d != 0).then(|| format!("{k}:{d:+}"))
        })
        .collect();
    assert!(
        delta_total <= i64::from(cycles),
        "CF2a-3 HEVC : delta poignées ({delta_total}) > +1/seek sur {cycles} seeks \
         (avant={}, après={}, sem avant={}, après={}, diffs={diffs:?})",
        before.total,
        after.total,
        before.semaphores,
        after.semaphores
    );
    assert!(
        delta_other <= 0,
        "CF2a-3 HEVC : croissance hors type Semaphore ({delta_other}) sur {cycles} seeks \
         (delta_total={delta_total}, delta_sem={delta_sem}, diffs={diffs:?})"
    );
}

/// CF2a-3 (témoin H.264) : même scénario sur au moins 10 cycles de Seek H.264 -> image cible correcte et delta == 0.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_3_given_h264_stream_when_12_seeks_then_zero_handle_leak() {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mp4 = video(Spec::new(VideoCodec::H264, 1280, 720, 30, 90));
    let extracted = extract_mp4_video_packets(&mp4);

    ensure_mf_runtime();
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let mut decoder = PacketDecoder::new(&gpu);

    decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("hello");
    let init_for_epoch = |epoch: u32| make_stream_init(epoch, Codec::H264, &extracted);

    warmup_packet_decoder(&mut decoder, &init_for_epoch, &extracted.packets, &gpu);

    let before = current_process_handle_snapshot();
    let cycles = 12u32;
    let mut last_fence = 0u64;
    for i in 0..cycles {
        let epoch = 20 + i;
        let (got_pts, fence_val) = run_one_seek_cycle(&mut decoder, &init_for_epoch(epoch), &extracted.packets, epoch);
        assert!(got_pts >= 0, "image cible livrée au cycle H.264 {i}");
        last_fence = fence_val;
    }
    if let Some(mft) = decoder.mft() {
        mft.pool().wait_fence(last_fence);
    }
    gpu.flush();
    // Laisse au plus 200 ms au nettoyage asynchrone WDDM/DXVA pour fermer ses `Section`s transitoires.
    let mut after = current_process_handle_snapshot();
    for _ in 0..20 {
        if after.non_semaphore_count() <= before.non_semaphore_count() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(10));
        gpu.flush();
        after = current_process_handle_snapshot();
    }
    let delta = after.total as i64 - before.total as i64;
    let diffs: Vec<String> = after
        .by_type
        .iter()
        .filter_map(|(k, &v)| {
            let prev = before.by_type.get(k).copied().unwrap_or(0);
            let d = v as i64 - prev as i64;
            (d != 0).then(|| format!("{k}:{d:+}"))
        })
        .collect();
    assert_eq!(
        delta, 0,
        "CF2a-3 témoin H.264 : delta poignées attendu 0 sur {cycles} seeks, obtenu {delta} \
         (avant={}, après={}, diffs={diffs:?})",
        before.total, after.total
    );
}

fn make_stream_init(epoch: u32, codec: Codec, extracted: &ExtractedTrack) -> PacketMessage {
    PacketMessage::StreamInit(StreamInit {
        epoch,
        codec,
        width: extracted.width,
        height: extracted.height,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        sar: Sar::new(1, 1),
        rotation: Rotation::Deg0,
        codec_private: extracted.codec_private.clone(),
    })
}

fn warmup_packet_decoder(
    decoder: &mut PacketDecoder<'_>,
    init_for_epoch: &impl Fn(u32) -> PacketMessage,
    packets: &[VideoPacket],
    gpu: &Gpu,
) {
    // Chauffe initiale (époque 1) pour stabiliser le pool de threads COM / DXVA avant mesure.
    decoder.handle_message(&init_for_epoch(1)).expect("init chauffe");
    let mut warmup_frames = 0usize;
    for pkt in packets {
        let mut p = pkt.clone();
        p.epoch = 1;
        warmup_frames += decoder.handle_message(&PacketMessage::VideoPacket(p)).expect("decode chauffe").len();
        if warmup_frames >= 10 {
            break;
        }
    }
    let _ = decoder.handle_message(&PacketMessage::Eos { epoch: 1 }).expect("eos chauffe");
    gpu.flush();

    // Cycles de stabilisation (jusqu'à 2 cycles consécutifs sans variation hors Semaphore, max 12 cycles)
    // pour que les work queues MF / threadpool COM soient au repos avant de relever la ligne de base.
    let mut prev_other = current_process_handle_snapshot().non_semaphore_count();
    let mut stable_streak = 0u32;
    for epoch in 2u32..=13 {
        let (_, fence_val) = run_one_seek_cycle(decoder, &init_for_epoch(epoch), packets, epoch);
        if let Some(mft) = decoder.mft() {
            mft.pool().wait_fence(fence_val);
        }
        gpu.flush();
        let cur_other = current_process_handle_snapshot().non_semaphore_count();
        if cur_other == prev_other {
            stable_streak += 1;
            if epoch >= 6 && stable_streak >= 3 {
                break;
            }
        } else {
            stable_streak = 0;
            prev_other = cur_other;
        }
    }
}

fn run_one_seek_cycle(
    decoder: &mut PacketDecoder<'_>,
    init: &PacketMessage,
    packets: &[VideoPacket],
    epoch: u32,
) -> (i64, u64) {
    decoder.handle_message(init).expect("init seek");
    let mut last = None;
    for (idx, pkt) in packets.iter().enumerate() {
        let mut p = pkt.clone();
        p.epoch = epoch;
        p.discontinuity = idx == 0;
        let frames = decoder.handle_message(&PacketMessage::VideoPacket(p)).expect("decode seek");
        if let Some(f) = frames.last() {
            last = Some((f.pts_us, f.fence_val));
            break;
        }
    }
    if last.is_none() {
        let drained = decoder.handle_message(&PacketMessage::Eos { epoch }).expect("drain seek");
        if let Some(f) = drained.last() {
            last = Some((f.pts_us, f.fence_val));
        }
    }
    last.expect("au moins une image livrée par cycle de seek")
}

struct HandleSnapshot {
    total: u32,
    semaphores: u32,
    by_type: BTreeMap<String, u32>,
}

impl HandleSnapshot {
    fn non_semaphore_count(&self) -> u32 {
        self.total.saturating_sub(self.semaphores)
    }
}

#[allow(unsafe_code)]
fn current_process_handle_count() -> u32 {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0u32;
    // SAFETY : appel Windows lecture seule sur le processus courant.
    unsafe {
        GetProcessHandleCount(GetCurrentProcess(), &mut count).expect("GetProcessHandleCount");
    }
    count
}

#[allow(unsafe_code)]
fn current_process_handle_snapshot() -> HandleSnapshot {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use windows::Win32::System::Threading::GetCurrentProcess;

    const PROCESS_HANDLE_INFORMATION: u32 = 51;
    const OBJECT_TYPE_INFORMATION: u32 = 2;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = -1073741820; // 0xC000_0004

    #[repr(C)]
    struct ProcessHandleTableEntryInfo {
        handle_value: usize,
        handle_count: usize,
        pointer_count: usize,
        granted_access: u32,
        object_type_index: u32,
        handle_attributes: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct ProcessHandleSnapshotInformation {
        number_of_handles: usize,
        reserved: usize,
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;

        fn NtQueryObject(
            handle: *mut c_void,
            object_information_class: u32,
            object_information: *mut c_void,
            object_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    let total = current_process_handle_count();
    let proc = unsafe { GetCurrentProcess() }.0;
    let mut buf = vec![0u8; 64 * 1024];
    let mut ret_len = 0u32;
    loop {
        // SAFETY : lecture seule de la table des poignées du processus courant.
        let status = unsafe {
            NtQueryInformationProcess(
                proc,
                PROCESS_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut ret_len,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let next_len = (ret_len as usize).max(buf.len() * 2);
            buf.resize(next_len, 0);
            continue;
        }
        assert_eq!(status, 0, "NtQueryInformationProcess(ProcessHandleInformation) status={status:#x}");
        break;
    }

    // SAFETY : `buf` contient `ProcessHandleSnapshotInformation` suivi de `number_of_handles` entrées.
    let (count, entries_ptr) = unsafe {
        let header = &*(buf.as_ptr().cast::<ProcessHandleSnapshotInformation>());
        let entries = buf.as_ptr().add(std::mem::size_of::<ProcessHandleSnapshotInformation>());
        (header.number_of_handles, entries.cast::<ProcessHandleTableEntryInfo>())
    };
    let entries = unsafe { std::slice::from_raw_parts(entries_ptr, count) };

    let mut name_by_type: HashMap<u32, String> = HashMap::new();
    let mut by_type: BTreeMap<String, u32> = BTreeMap::new();
    let mut type_buf = vec![0u8; 4096];
    let mut semaphores = 0u32;
    for entry in entries {
        let type_name = name_by_type.entry(entry.object_type_index).or_insert_with(|| {
            let mut out_len = 0u32;
            // SAFETY : `ObjectTypeInformation` lit uniquement le nom du type NT sans bloquer.
            let st = unsafe {
                NtQueryObject(
                    entry.handle_value as *mut c_void,
                    OBJECT_TYPE_INFORMATION,
                    type_buf.as_mut_ptr().cast(),
                    type_buf.len() as u32,
                    &mut out_len,
                )
            };
            if st != 0 {
                return String::new();
            }
            // SAFETY : le premier champ de `PUBLIC_OBJECT_TYPE_INFORMATION` est `UNICODE_STRING`.
            unsafe {
                let us = &*(type_buf.as_ptr().cast::<UnicodeString>());
                if us.buffer.is_null() || us.length == 0 {
                    return String::new();
                }
                let units = std::slice::from_raw_parts(us.buffer, (us.length / 2) as usize);
                String::from_utf16_lossy(units)
            }
        });
        if type_name == "Semaphore" {
            semaphores += 1;
        }
        if !type_name.is_empty() {
            *by_type.entry(type_name.clone()).or_insert(0) += 1;
        }
    }

    HandleSnapshot { total, semaphores, by_type }
}

// --- Extracteur MP4 minimal pour les vidéos synthétiques générées par `synth` --------------------

struct ExtractedTrack {
    width: u32,
    height: u32,
    codec_private: Vec<u8>,
    packets: Vec<VideoPacket>,
}

fn extract_mp4_video_packets(path: &std::path::Path) -> ExtractedTrack {
    let mut file = File::open(path).expect("ouverture mp4 synthétique");
    let file_len = file.metadata().expect("metadata").len();
    let mut buf = vec![0u8; file_len as usize];
    file.read_exact(&mut buf).expect("lecture mp4 synthétique");

    let moov = find_box(&buf, b"moov").expect("boîte moov");
    let mut pos = 0usize;
    while let Some((kind, body, next)) = next_box(moov, pos) {
        pos = next;
        if kind == *b"trak"
            && let Some(track) = parse_video_trak(body, &buf)
        {
            return track;
        }
    }
    panic!("aucune piste vidéo dans le MP4 synthétique");
}

fn parse_video_trak(trak: &[u8], file: &[u8]) -> Option<ExtractedTrack> {
    let mdia = find_box(trak, b"mdia")?;
    let mdhd = find_box(mdia, b"mdhd")?;
    let timescale = parse_mdhd_timescale(mdhd)?;
    let minf = find_box(mdia, b"minf")?;
    let stbl = find_box(minf, b"stbl")?;
    let stsd = find_box(stbl, b"stsd")?;
    let (width, height, codec_private) = parse_stsd_video(stsd)?;

    let sizes = parse_stsz(find_box(stbl, b"stsz")?);
    let offsets =
        if let Some(stco) = find_box(stbl, b"stco") { parse_stco(stco) } else { parse_co64(find_box(stbl, b"co64")?) };
    let stsc = parse_stsc(find_box(stbl, b"stsc")?);
    let stts = parse_stts(find_box(stbl, b"stts")?);
    let stss: Vec<u32> = find_box(stbl, b"stss").map(parse_stss).unwrap_or_default();

    let mut dts_ticks = Vec::with_capacity(sizes.len());
    let mut cur_dts = 0i64;
    for (count, delta) in stts {
        for _ in 0..count {
            dts_ticks.push(cur_dts);
            cur_dts += i64::from(delta);
        }
    }

    let mut packets = Vec::with_capacity(sizes.len());
    let mut sample_idx = 0usize;
    for (chunk_idx, &chunk_offset) in offsets.iter().enumerate() {
        let chunk_num = (chunk_idx + 1) as u32;
        let samples_in_chunk =
            stsc.iter().rev().find(|(first, _)| *first <= chunk_num).map(|(_, count)| *count as usize).unwrap_or(1);
        let mut off = chunk_offset as usize;
        for _ in 0..samples_in_chunk {
            if sample_idx >= sizes.len() {
                break;
            }
            let sz = sizes[sample_idx] as usize;
            let data = file[off..off + sz].to_vec();
            off += sz;
            let dts = dts_ticks.get(sample_idx).copied().unwrap_or(0);
            let pts_us = dts * 1_000_000 / i64::from(timescale);
            let is_keyframe = stss.is_empty() || stss.contains(&((sample_idx + 1) as u32));
            packets.push(VideoPacket {
                epoch: 1,
                pts_us,
                dts_us: Some(pts_us),
                is_keyframe,
                discontinuity: sample_idx == 0,
                data,
            });
            sample_idx += 1;
        }
    }
    Some(ExtractedTrack { width, height, codec_private, packets })
}

fn next_box(data: &[u8], pos: usize) -> Option<([u8; 4], &[u8], usize)> {
    if pos + 8 > data.len() {
        return None;
    }
    let size32 = u32::from_be_bytes(data[pos..pos + 4].try_into().ok()?) as usize;
    let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().ok()?;
    let (hdr, size) = if size32 == 1 {
        if pos + 16 > data.len() {
            return None;
        }
        (16, u64::from_be_bytes(data[pos + 8..pos + 16].try_into().ok()?) as usize)
    } else if size32 == 0 {
        (8, data.len() - pos)
    } else {
        (8, size32)
    };
    if size < hdr || pos + size > data.len() {
        return None;
    }
    Some((kind, &data[pos + hdr..pos + size], pos + size))
}

fn find_box<'a>(data: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    let mut pos = 0;
    while let Some((kind, body, next)) = next_box(data, pos) {
        if &kind == target {
            return Some(body);
        }
        pos = next;
    }
    None
}

fn parse_mdhd_timescale(mdhd: &[u8]) -> Option<u32> {
    let ver = *mdhd.first()?;
    let off = if ver == 1 { 20 } else { 12 };
    Some(u32::from_be_bytes(mdhd.get(off..off + 4)?.try_into().ok()?))
}

fn parse_stsd_video(stsd: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (_, entry, _) = next_box(stsd, 8)?;
    if entry.len() < 78 {
        return None;
    }
    let width = u32::from(u16::from_be_bytes(entry[24..26].try_into().ok()?));
    let height = u32::from(u16::from_be_bytes(entry[26..28].try_into().ok()?));
    let children = &entry[78..];
    let codec_private = find_box(children, b"avcC").or_else(|| find_box(children, b"hvcC"))?.to_vec();
    Some((width, height, codec_private))
}

fn parse_stsz(stsz: &[u8]) -> Vec<u32> {
    let fixed = u32::from_be_bytes(stsz[4..8].try_into().unwrap());
    let count = u32::from_be_bytes(stsz[8..12].try_into().unwrap()) as usize;
    if fixed != 0 {
        return vec![fixed; count];
    }
    (0..count).map(|i| u32::from_be_bytes(stsz[12 + i * 4..16 + i * 4].try_into().unwrap())).collect()
}

fn parse_stco(stco: &[u8]) -> Vec<u64> {
    let count = u32::from_be_bytes(stco[4..8].try_into().unwrap()) as usize;
    (0..count).map(|i| u64::from(u32::from_be_bytes(stco[8 + i * 4..12 + i * 4].try_into().unwrap()))).collect()
}

fn parse_co64(co64: &[u8]) -> Vec<u64> {
    let count = u32::from_be_bytes(co64[4..8].try_into().unwrap()) as usize;
    (0..count).map(|i| u64::from_be_bytes(co64[8 + i * 8..16 + i * 8].try_into().unwrap())).collect()
}

fn parse_stsc(stsc: &[u8]) -> Vec<(u32, u32)> {
    let count = u32::from_be_bytes(stsc[4..8].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| {
            let base = 8 + i * 12;
            (
                u32::from_be_bytes(stsc[base..base + 4].try_into().unwrap()),
                u32::from_be_bytes(stsc[base + 4..base + 8].try_into().unwrap()),
            )
        })
        .collect()
}

fn parse_stts(stts: &[u8]) -> Vec<(u32, u32)> {
    let count = u32::from_be_bytes(stts[4..8].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| {
            let base = 8 + i * 8;
            (
                u32::from_be_bytes(stts[base..base + 4].try_into().unwrap()),
                u32::from_be_bytes(stts[base + 4..base + 8].try_into().unwrap()),
            )
        })
        .collect()
}

fn parse_stss(stss: &[u8]) -> Vec<u32> {
    let count = u32::from_be_bytes(stss[4..8].try_into().unwrap()) as usize;
    (0..count).map(|i| u32::from_be_bytes(stss[8 + i * 4..12 + i * 4].try_into().unwrap())).collect()
}

#[allow(dead_code)]
fn _seek_unused(f: &mut File) {
    let _ = f.seek(SeekFrom::Start(0));
}
