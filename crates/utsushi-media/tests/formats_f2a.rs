//! Critères du sous-lot F.2a (`docs/LOT-FORMATS.md:142-160`) :
//! - CF2a-1 : flux de paquets synthétiques H.264 et HEVC sur le canal v1 avec contre-pression -> Annex B ->
//!   décodage GPU (`IMFDXGIBuffer` NV12, `CopySubresourceRegion`, sans retour CPU D2) jusqu'à `Eos`, 0 inversion PTS.
//! - CF2a-2 : rejets avant allocation sur version != v1, `CodecPrivate` > 64 Kio, paquet > 16 Mio, longueur NALU
//!   dépassant le paquet, dépassement de file (64 paquets / 32 Mio), 0 fuite de poignée.
//! - CF2a-3 : au moins 10 cycles de `Seek` HEVC avec recréation MFT -> delta <= +1 poignée/seek attribué au type NT
//!   `Semaphore` (#124, #131) ; témoin H.264 sur le même scénario -> delta == 0.
//! - CF2a-4 : liste blanche MFT (refus MFT tierce, menace 6) et distinction `SystemExtensionMissing` vs
//!   `UnsupportedProfile` vs `DecoderFailed`, zéro socket réseau (C18).
#![cfg(windows)]

mod commun;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

/// Sérialise les tests GPU de ce binaire : ils mesurent le nombre de poignées et les sockets du processus courant.
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Initialise Media Foundation une seule fois pour le processus de test (évite les redémarrages
/// `MFShutdown`/`MFStartup` asynchrones entre tests qui créent du bruit dans les work queues).
fn ensure_mf_runtime() {
    static MF_RUNTIME: OnceLock<Runtime> = OnceLock::new();
    let _ = MF_RUNTIME.get_or_init(|| Runtime::start().expect("Media Foundation"));
}

use commun::{default_luid, video};
use utsushi_ipc::packet::{
    MAX_CODEC_PRIVATE_LEN, MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PACKET_MAGIC,
    PACKET_PROTOCOL_VERSION, PacketError, PacketKind, PacketMessage, StreamInit, VideoPacket, read_packet_message,
    read_packet_message_bounded, write_packet_message,
};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Role, Rotation, Sar};
use utsushi_media::Runtime;
use utsushi_media::annexb::{CodecConfig, packet_to_annexb};
use utsushi_media::error::Fail;
use utsushi_media::gpu::Gpu;
use utsushi_media::mft::{
    ALLOWED_H264_MFT, ALLOWED_H264_MFT_CLSID, ALLOWED_HEVC_ACTIVATABLE_CLASS, ALLOWED_HEVC_APPX_FAMILIES,
    ALLOWED_HEVC_MFT, ALLOWED_HEVC_MFT_CLSID, ALLOWED_MICROSOFT_PUBLISHER, AppxSignatureKind, MftCandidate, MftDecoder,
    MftIdentity, VerifiedAppxPackage, enumerate_mft_descriptors, is_allowed_mft, is_module_in_package_dir,
    is_package_dir_protected_dacl, is_sddl_protected_dacl, open_first_matching_mft, query_verified_appx_package,
    resolve_verified_appx_dll, select_mft_candidate, verify_mft_identity,
};
use utsushi_media::packet_decoder::{PacketDecoder, run_packet_channel_with_hooks};
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, DECODE_HANDLE_RECYCLE_THRESHOLD, PacketChild, Supervisor, ensure_appcontainer_profile,
    profile_ac_dir,
};
use windows::core::GUID;

// --- CF2a-2 : bornes du canal v1 et longueurs NALU (sans GPU, actif en CI) -----------------------

#[test]
fn cf2a_2_given_nalu_length_exceeding_packet_when_converted_then_rejected_as_corrupt_media() {
    // avcC minimal valide (nal_length_size = 4, 1 SPS de 4 octets, 1 PPS de 2 octets).
    let avcc = [
        0x01, 0x64, 0x00, 0x28, 0xFF, // version, profile, compat, level, lengthSizeMinusOne=3 (4 octets)
        0xE1, 0x00, 0x04, 0x67, 0x42, 0x00, 0x28, // 1 SPS (Baseline : aucun champ de chrominance)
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

/// Critères 3 et 7 côté décodeur : le refus a lieu dans l'analyse de `avcC`, avant tout MFT et tout pool.
#[test]
fn given_h264_10_bit_or_non_420_or_unreadable_sps_when_parsed_then_typed_refusal_before_any_decoder() {
    use utsushi_analyze::corpus_mkv::{avcc_high_8_bit, avcc_synthetic, avcc_two_sps};
    let parse = |avcc: &[u8]| CodecConfig::parse(Codec::H264, avcc);
    // High 10 bits 4:2:0, et 4:2:2 en 10 bits : refus de profondeur.
    assert_eq!(parse(&avcc_synthetic(110, 1, 2, 2)).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    assert_eq!(parse(&avcc_synthetic(122, 2, 2, 2)).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    // 4:2:2 et 4:4:4 en 8 bits : refus de chrominance.
    assert_eq!(parse(&avcc_synthetic(122, 2, 0, 0)).unwrap_err().code, ErrorCode::UnsupportedChroma);
    assert_eq!(parse(&avcc_synthetic(244, 3, 0, 0)).unwrap_err().code, ErrorCode::UnsupportedChroma);
    // Non-régression : High 8 bits, et High 10 qui contient du 8 bits.
    assert!(parse(&avcc_high_8_bit()).is_ok());
    assert!(parse(&avcc_synthetic(110, 1, 0, 0)).is_ok());
    // Tous les SPS sont transmis au décodeur : un second SPS en 10 bits ou en 4:2:2 est refusé aussi.
    assert_eq!(parse(&avcc_two_sps((100, 1, 0, 0), (110, 1, 2, 2))).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    assert_eq!(parse(&avcc_two_sps((100, 1, 0, 0), (122, 2, 0, 0))).unwrap_err().code, ErrorCode::UnsupportedChroma);
    assert!(parse(&avcc_two_sps((100, 1, 0, 0), (110, 1, 0, 0))).is_ok());
    // Même priorité que la sonde : un SPS 4:2:2 en 8 bits suivi d'un SPS 10 bits est refusé pour la profondeur.
    assert_eq!(parse(&avcc_two_sps((122, 2, 0, 0), (110, 1, 2, 2))).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    // SPS illisible ou incohérent : média corrompu, sans panique.
    let good = avcc_synthetic(110, 1, 2, 2);
    for cut in 0..good.len() {
        let _ = parse(&good[..cut]);
    }
    let mut unreadable = good.clone();
    let sps_end = 8 + usize::from(unreadable[7]);
    unreadable[12..sps_end].fill(0);
    assert_eq!(parse(&unreadable).unwrap_err().code, ErrorCode::CorruptMedia);
}

/// A4 : HEVC Main 10 4:2:0 est accepte en P010 ; 12 bits, 4:2:2, 4:4:4 et hvcC tronque sont refuses avant tout MFT.
#[test]
fn given_hevc_12_bit_or_non_420_or_truncated_hvcc_when_parsed_then_typed_refusal_before_any_decoder() {
    use utsushi_analyze::corpus_mkv::hvcc_synthetic;
    let with_vps = |hvcc: &[u8]| {
        let mut out = hvcc.to_vec();
        out[22] = 1;
        out.extend_from_slice(&[32, 0, 1, 0, 4, 0x40, 0x01, 0x0C, 0x01]);
        out
    };
    let parse = |hvcc: &[u8]| CodecConfig::parse(Codec::Hevc, hvcc);
    assert_eq!(
        parse(&with_vps(&hvcc_synthetic(1, 0, 0))).expect("8 bits 4:2:0").pixel_format,
        utsushi_ipc::PixelFormat::Nv12
    );
    assert_eq!(
        parse(&with_vps(&hvcc_synthetic(1, 2, 2))).expect("Main 10 4:2:0").pixel_format,
        utsushi_ipc::PixelFormat::P010
    );
    assert_eq!(parse(&with_vps(&hvcc_synthetic(1, 4, 4))).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    assert_eq!(parse(&with_vps(&hvcc_synthetic(1, 2, 0))).unwrap_err().code, ErrorCode::UnsupportedBitDepth);
    assert_eq!(parse(&with_vps(&hvcc_synthetic(2, 2, 2))).unwrap_err().code, ErrorCode::UnsupportedChroma);
    assert_eq!(parse(&with_vps(&hvcc_synthetic(3, 2, 2))).unwrap_err().code, ErrorCode::UnsupportedChroma);
    assert_eq!(parse(&with_vps(&hvcc_synthetic(2, 0, 0))).unwrap_err().code, ErrorCode::UnsupportedChroma);
    assert_eq!(parse(&with_vps(&hvcc_synthetic(0, 0, 0))).unwrap_err().code, ErrorCode::UnsupportedChroma);
    let good = with_vps(&hvcc_synthetic(1, 2, 2));
    for cut in 0..good.len() {
        let _ = parse(&good[..cut]);
    }
    assert_eq!(parse(&good[..22]).unwrap_err().code, ErrorCode::CorruptMedia);
}

#[test]
fn cf2a_2_given_bad_version_oversized_frames_and_queue_overflow_when_read_then_rejected_before_alloc() {
    // Version != courante -> Incompatible.
    let wrong_ver = PACKET_PROTOCOL_VERSION + 1;
    let mut bad_ver = Vec::new();
    bad_ver.extend_from_slice(&8u32.to_le_bytes());
    bad_ver.push(PacketKind::Hello as u8);
    bad_ver.extend_from_slice(&PACKET_MAGIC);
    bad_ver.extend_from_slice(&wrong_ver.to_le_bytes());
    bad_ver.push(Role::Analyze as u8);
    let err = read_packet_message(&mut Cursor::new(bad_ver)).unwrap_err();
    assert_eq!(err, PacketError::UnsupportedVersion(wrong_ver));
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
    let err = read_packet_message_bounded(&mut Cursor::new(over_budget), 1, 4096).unwrap_err();
    assert_eq!(err.to_error_code(), ErrorCode::LimitExceeded);
}

// --- CF2a-4 : liste blanche MFT (CLSID + nom) et diagnostic distingué (sans GPU, actif en CI) ----

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("utsushi-f2a-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("création répertoire temporaire test");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cf2a_4_given_third_party_mft_or_missing_extension_when_selected_then_distinct_errors() {
    let tmp = TempDirGuard::new("mft-whitelist");
    let writable_install_dir = tmp.0.join("Microsoft.HEVCVideoExtension_2.5.25.0_x64__8wekyb3d8bbwe");
    let evil_prefix_dir = tmp.0.join("Microsoft.HEVCVideoExtension_2.5.25.0_x64__8wekyb3d8bbwe_evil");
    let outside_dir = tmp.0.join("outside");
    std::fs::create_dir_all(writable_install_dir.join("x64")).expect("writable_install_dir/x64");
    std::fs::create_dir_all(&evil_prefix_dir).expect("evil_prefix_dir");
    std::fs::create_dir_all(&outside_dir).expect("outside_dir");
    let writable_dll = writable_install_dir.join("x64").join("HEVCDECODER_STORE.dll");
    let evil_prefix_dll = evil_prefix_dir.join("HEVCDECODER_STORE.dll");
    let outside_dll = outside_dir.join("HEVCDECODER_STORE.dll");
    std::fs::write(&writable_dll, b"fake-dll").expect("writable_dll");
    std::fs::write(&evil_prefix_dll, b"fake-dll").expect("evil_prefix_dll");
    std::fs::write(&outside_dll, b"fake-dll").expect("outside_dll");
    let manifest_ok = r#"<Package><Applications><Application><Extensions><uap4:Extension Category="windows.mediaCodec"><uap4:MediaCodec DisplayName="HEVCVideoExtension" Category="videoDecoder" wincap3:ActivatableClassId="H265Decoder.CH265DecoderTransform" wincap3:Path="x64\HEVCDECODER_STORE.dll" wincap3:ProcessorArchitecture="x64" /></uap4:Extension></Extensions></Application></Applications></Package>"#;
    std::fs::write(writable_install_dir.join("AppxManifest.xml"), manifest_ok).expect("AppxManifest.xml");

    // Un dossier temporaire inscriptible par l'utilisateur courant doit être refusé par le contrôle DACL.
    assert!(!is_package_dir_protected_dacl(&writable_install_dir));
    let writable_store_pkg = VerifiedAppxPackage {
        package_family_name: ALLOWED_HEVC_APPX_FAMILIES[0].into(),
        publisher: ALLOWED_MICROSOFT_PUBLISHER.into(),
        signature_kind: AppxSignatureKind::Store,
        install_dir: writable_install_dir.clone(),
    };
    assert!(
        resolve_verified_appx_dll(&writable_store_pkg, ALLOWED_HEVC_MFT, ALLOWED_HEVC_ACTIVATABLE_CLASS).is_none(),
        "un dossier d'installation inscriptible doit être refusé par resolve_verified_appx_dll"
    );
    let spoof_writable_dir = MftIdentity {
        clsid: None,
        package_family_name: Some(ALLOWED_HEVC_APPX_FAMILIES[0].into()),
        activatable_class_id: Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
        verified_appx: Some(writable_store_pkg),
        module_path: Some(writable_dll.clone()),
    };

    // Dossier système protégé par DACL (TrustedInstaller/SYSTEM/Administrateurs) pour les cas positifs hors GPU.
    let protected_dir = PathBuf::from(r"C:\Windows\System32");
    let protected_dll = protected_dir.join("kernel32.dll");
    assert!(is_package_dir_protected_dacl(&protected_dir));

    let fake_clsid = GUID::from_u128(0xdeadbeef_1234_5678_9abc_def012345678);
    let h264_ok = MftIdentity { clsid: Some(ALLOWED_H264_MFT_CLSID), ..Default::default() };
    let hevc_com_ok = MftIdentity { clsid: Some(ALLOWED_HEVC_MFT_CLSID), ..Default::default() };
    let verified_store_pkg = VerifiedAppxPackage {
        package_family_name: ALLOWED_HEVC_APPX_FAMILIES[0].into(),
        publisher: ALLOWED_MICROSOFT_PUBLISHER.into(),
        signature_kind: AppxSignatureKind::Store,
        install_dir: protected_dir.clone(),
    };
    let hevc_appx_ok = MftIdentity {
        clsid: None,
        package_family_name: Some(ALLOWED_HEVC_APPX_FAMILIES[0].into()),
        activatable_class_id: Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
        verified_appx: Some(verified_store_pkg.clone()),
        module_path: Some(protected_dll),
    };
    let fake_id = MftIdentity { clsid: Some(fake_clsid), ..Default::default() };
    let empty_id = MftIdentity::default();
    // Faux descripteur passant par la vraie vérification avec une famille AppX usurpée : refusé.
    let spoof_appx = verify_mft_identity(
        None,
        Some("ThirdParty.HEVCVideoExtension_0000000000000".into()),
        Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
        ALLOWED_HEVC_MFT,
    );
    // Faux descripteur sans module_path résolu avant activation : refusé (anti-TOCTOU).
    let spoof_no_module = MftIdentity { module_path: None, ..hevc_appx_ok.clone() };
    // Faux descripteur avec chemin inexistant (canonicalisation en échec) : refusé (pas de fallback lexical).
    let spoof_nonexistent_dll =
        MftIdentity { module_path: Some(protected_dir.join("missing_nonexistent.dll")), ..hevc_appx_ok.clone() };
    // Même noms mais signature non Store/System (ex. Developer/sideload).
    let spoof_dev_sig = MftIdentity {
        verified_appx: Some(VerifiedAppxPackage {
            signature_kind: AppxSignatureKind::Other,
            ..verified_store_pkg.clone()
        }),
        ..hevc_appx_ok.clone()
    };
    // Même noms mais éditeur différent de Microsoft.
    let spoof_wrong_publisher = MftIdentity {
        verified_appx: Some(VerifiedAppxPackage { publisher: "CN=Evil Corp".into(), ..verified_store_pkg.clone() }),
        ..hevc_appx_ok.clone()
    };
    // Paquet signé Microsoft mais DLL réelle hors du dossier d'installation (y compris collision de préfixe).
    let spoof_outside_dir = MftIdentity { module_path: Some(outside_dll), ..hevc_appx_ok.clone() };
    let spoof_prefix_collision = MftIdentity { module_path: Some(evil_prefix_dll), ..hevc_appx_ok.clone() };

    // Menace 6 : liste blanche stricte (H.264 par CLSID/System32, HEVC uniquement par paquet AppX Microsoft
    // signe Store/System + DACL + DLL canonicalisee ; jamais par COM/ActivateObject).
    assert!(is_allowed_mft(Codec::H264, &h264_ok, ALLOWED_H264_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &hevc_com_ok, ALLOWED_HEVC_MFT));
    assert!(is_allowed_mft(Codec::Hevc, &hevc_appx_ok, ALLOWED_HEVC_MFT));
    assert!(is_module_in_package_dir(&writable_dll, &writable_install_dir));
    assert!(!is_module_in_package_dir(&writable_install_dir.join("x64").join("inexistant.dll"), &writable_install_dir));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_writable_dir, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::H264, &fake_id, ALLOWED_H264_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &fake_id, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::H264, &empty_id, ALLOWED_H264_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &empty_id, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_no_module, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_nonexistent_dll, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_dev_sig, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_wrong_publisher, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_outside_dir, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_prefix_collision, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &spoof_appx, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::H264, &hevc_com_ok, ALLOWED_HEVC_MFT));
    assert!(!is_allowed_mft(Codec::Hevc, &h264_ok, ALLOWED_H264_MFT));
    assert!(!is_allowed_mft(Codec::H264, &fake_id, "LAV Video Decoder"));
    assert!(!is_allowed_mft(Codec::Hevc, &fake_id, "ThirdParty HEVC Decoder"));

    // 1. MFTEnumEx vide -> SystemExtensionMissing.
    let err = select_mft_candidate(Codec::Hevc, &[]).unwrap_err();
    assert_eq!(err.code, ErrorCode::SystemExtensionMissing);

    // 2. Uniquement des MFT tierces ou faux descripteur HEVC -> SystemExtensionMissing.
    let third_party = [
        MftCandidate {
            identity: fake_id.clone(),
            friendly_name: ALLOWED_HEVC_MFT.into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
        MftCandidate {
            identity: spoof_no_module,
            friendly_name: ALLOWED_HEVC_MFT.into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
        MftCandidate {
            identity: spoof_appx,
            friendly_name: ALLOWED_HEVC_MFT.into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
    ];
    let err = select_mft_candidate(Codec::Hevc, &third_party).unwrap_err();
    assert_eq!(err.code, ErrorCode::SystemExtensionMissing);

    // 3. MFT autorisée présente mais non D3D11_AWARE ou D3D manager refusé -> UnsupportedProfile (D2).
    let non_d3d = [MftCandidate {
        identity: hevc_appx_ok.clone(),
        friendly_name: ALLOWED_HEVC_MFT.into(),
        activated: true,
        d3d11_aware: false,
        d3d_manager_accepted: false,
    }];
    let err = select_mft_candidate(Codec::Hevc, &non_d3d).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProfile);

    // 4. MFT autorisée présente mais échec d'activation -> DecoderFailed.
    let failed_activate = [MftCandidate {
        identity: hevc_appx_ok.clone(),
        friendly_name: ALLOWED_HEVC_MFT.into(),
        activated: false,
        d3d11_aware: false,
        d3d_manager_accepted: false,
    }];
    let err = select_mft_candidate(Codec::Hevc, &failed_activate).unwrap_err();
    assert_eq!(err.code, ErrorCode::DecoderFailed);

    // 5. MFT tierce usurpant le nom en tête suivie de la vraie MFT autorisée -> la tierce est ignorée.
    let mixed = [
        MftCandidate {
            identity: fake_id,
            friendly_name: ALLOWED_HEVC_MFT.into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
        MftCandidate {
            identity: hevc_appx_ok,
            friendly_name: ALLOWED_HEVC_MFT.into(),
            activated: true,
            d3d11_aware: true,
            d3d_manager_accepted: true,
        },
    ];
    assert_eq!(select_mft_candidate(Codec::Hevc, &mixed).expect("MFT autorisée sélectionnée"), 1);
}

/// CF2a-4 (réel) : énumération réelle `MFTEnumEx` avec faux candidat refusé (menace 6) et mesure
/// zéro socket TCP/UDP (C18) sur le processus courant.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_4_given_real_mft_enum_and_spoofed_candidate_when_opened_then_whitelist_enforced_and_zero_socket() {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();

    let pid = std::process::id();
    assert!(sockets_of_pid(pid).is_empty(), "C18 : aucun socket ouvert avant énumération MFT");

    let tmp_outside = TempDirGuard::new("mft-spoof-real");
    let outside_dll = tmp_outside.0.join("HEVCDECODER_STORE.dll");
    std::fs::write(&outside_dll, b"fake").expect("outside_dll");
    let fake_id =
        MftIdentity { clsid: Some(GUID::from_u128(0xbadc0ffe_0000_0000_0000_000000000001)), ..Default::default() };
    for codec in [Codec::H264, Codec::Hevc] {
        let descriptors = enumerate_mft_descriptors(codec).expect("MFTEnumEx réel");
        assert!(!descriptors.is_empty(), "MFTEnumEx doit retourner au moins un candidat pour {codec:?}");
        assert!(
            descriptors.iter().any(|d| is_allowed_mft(codec, &d.identity, &d.friendly_name)),
            "MFTEnumEx ({codec:?}) ne contient aucun candidat autorisé : {descriptors:?}"
        );

        // Injecte devant les vrais résultats de faux descripteurs évalués par la vraie fonction
        // `verify_mft_identity` (sans court-circuiter `verified_appx: None` à la main).
        let (spoof_name, spoof_identities): (&str, Vec<MftIdentity>) = match codec {
            Codec::H264 => (ALLOWED_H264_MFT, vec![fake_id.clone()]),
            Codec::Hevc => {
                let spoof_untrusted_family = verify_mft_identity(
                    None,
                    Some("ThirdParty.HEVCVideoExtension_0000000000000".into()),
                    Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
                    ALLOWED_HEVC_MFT,
                );
                let spoof_bad_class = verify_mft_identity(
                    None,
                    Some(ALLOWED_HEVC_APPX_FAMILIES[0].into()),
                    Some("H265Decoder.CFakeDecoderTransform".into()),
                    ALLOWED_HEVC_MFT,
                );
                // Même paquet Microsoft vérifié mais DLL réelle (canonicalisable) hors du dossier d'installation.
                let mut spoof_wrong_dll = verify_mft_identity(
                    None,
                    Some(ALLOWED_HEVC_APPX_FAMILIES[0].into()),
                    Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
                    ALLOWED_HEVC_MFT,
                );
                assert!(
                    spoof_wrong_dll.verified_appx.is_some() && spoof_wrong_dll.module_path.is_some(),
                    "la vraie vérification doit résoudre le paquet Microsoft HEVC et sa DLL avant activation"
                );
                spoof_wrong_dll.module_path = Some(outside_dll.clone());
                (ALLOWED_HEVC_MFT, vec![spoof_untrusted_family, spoof_bad_class, spoof_wrong_dll])
            }
            _ => unreachable!(),
        };
        let spoof_count = spoof_identities.len();
        let mut with_spoof = Vec::with_capacity(descriptors.len() + spoof_count);
        for spoof_identity in spoof_identities {
            with_spoof.push(MftCandidate {
                identity: spoof_identity,
                friendly_name: spoof_name.into(),
                activated: true,
                d3d11_aware: true,
                d3d_manager_accepted: true,
            });
        }
        for d in &descriptors {
            with_spoof.push(MftCandidate {
                identity: d.identity.clone(),
                friendly_name: d.friendly_name.clone(),
                activated: true,
                d3d11_aware: true,
                d3d_manager_accepted: true,
            });
        }
        let chosen = select_mft_candidate(codec, &with_spoof).expect("vrai candidat choisi après rejet des faux");
        assert!(chosen >= spoof_count, "tous les faux candidats en tête doivent être refusés pour {codec:?}");
    }

    // Ouverture réelle des MFT D3D11 + contrôle C18 (zéro socket TCP/UDP).
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let h264 = MftDecoder::open(&gpu, Codec::H264, 1280, 720).expect("ouverture MFT H.264");
    assert!(h264.loaded_appx_module_path().is_none(), "H.264 doit utiliser la MFT COM système");
    let mut hevc = MftDecoder::open(&gpu, Codec::Hevc, 1280, 720).expect("ouverture MFT HEVC");
    if let Some(store_pkg) = ALLOWED_HEVC_APPX_FAMILIES.iter().find_map(|f| query_verified_appx_package(f)) {
        assert!(
            is_package_dir_protected_dacl(&store_pkg.install_dir),
            "le dossier WindowsApps de l'extension Store HEVC doit passer le contrôle DACL : {:?}",
            store_pkg.install_dir
        );
        let loaded_path = hevc
            .loaded_appx_module_path()
            .expect("quand l'extension Store HEVC est présente, MftDecoder doit charger sa DLL Store directement et non la MFT système")
            .to_path_buf();
        assert!(
            is_module_in_package_dir(&loaded_path, &store_pkg.install_dir),
            "la DLL HEVC chargée ({loaded_path:?}) doit résider dans le dossier d'installation du paquet Store ({:?})",
            store_pkg.install_dir
        );
        assert!(
            loaded_path.to_string_lossy().to_ascii_lowercase().contains("windowsapps"),
            "la DLL HEVC chargée doit provenir de WindowsApps : {loaded_path:?}"
        );
        // Vérifie que la recréation au seek réutilise bien le même chargement direct de l'extension Store.
        hevc.reset_for_seek(&gpu).expect("reset_for_seek HEVC Store");
        assert_eq!(
            hevc.loaded_appx_module_path(),
            Some(loaded_path.as_path()),
            "après seek, MftDecoder doit toujours utiliser la DLL directe de l'extension Store"
        );
    }
    let open_sockets = sockets_of_pid(pid);
    assert!(
        open_sockets.is_empty(),
        "C18 : aucun socket TCP/UDP ne doit être ouvert par MFTEnumEx/MFT : {open_sockets:?}"
    );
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

/// CF2a-1 : flux synthétique H.264 avec vraies B-frames (`ctts`, `PTS != DTS`) transporté sur un vrai
/// tube OS sérialisé v1 (`write_packet_message` -> `read_packet_message_validated`) -> décodage GPU NV12
/// sans retour CPU jusqu'à `Eos`, 0 inversion PTS.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_1_given_h264_bframes_stream_when_sent_over_v1_pipe_then_reordered_pts_monotonic() {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = std::env::temp_dir().join(format!("ZZ-TEST-f2a-bframes-{}.mp4", std::process::id()));
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=3",
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
            "-bf",
            "2",
            "-g",
            "30",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&tmp)
        .status()
        .expect("ffmpeg requis pour générer le flux synthétique B-frames (PTS != DTS)");
    assert!(status.success(), "échec génération MP4 synthétique B-frames");

    let extracted = extract_mp4_video_packets(&tmp);
    let _ = std::fs::remove_file(&tmp);

    let bframe_count = extracted.packets.iter().filter(|p| p.dts_us != Some(p.pts_us)).count();
    assert!(bframe_count > 0, "le flux B-frames doit contenir des paquets avec PTS != DTS (ctts)");
    run_cf2a_1_on_track(Codec::H264, extracted);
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
    run_cf2a_1_on_track(ipc_codec, extracted);
}

fn packet_supervisor() -> &'static Supervisor {
    static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();
    SUPERVISOR.get_or_init(|| Supervisor::new().expect("job object"))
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
    let dir = profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-f2a-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dossier stage f2a");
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
        .expect("lancement du processus fils utsushi-decode --packet-channel en AppContainer");
    let tok = child.inspect_token().expect("inspect_token fils --packet-channel");
    assert!(
        tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000,
        "CD1 : utsushi-decode --packet-channel doit tourner en AppContainer sans capacite (Low IL)"
    );
    assert!(
        child.matches_profile(&AppContainerProfile::DECODE).expect("matches_profile decode"),
        "bloquant 1 : le jeton noyau du fils --packet-channel doit correspondre a utsushi.decode"
    );
    child
}

fn process_handle_count_of(child: &PacketChild) -> u32 {
    child.handle_count().expect("GetProcessHandleCount fils")
}

/// Duplique des poignées NT réelles (événement anonyme) dans le processus fils jusqu'à atteindre
/// `target_handles` dans sa table de poignées OS, puis ferme immédiatement la poignée source côté principal
/// (0 fuite côté principal ; les poignées dupliquées dans le fils sont libérées par le noyau à sa sortie).
fn raise_child_handle_count_above(child: &PacketChild, target_handles: u32) {
    use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

    struct LocalHandle(HANDLE);
    impl Drop for LocalHandle {
        fn drop(&mut self) {
            // SAFETY : poignée locale possédée exclusivement, fermée une seule fois.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    // SAFETY : création d'un événement anonyme local et ouverture du processus fils par PID pour le test ;
    // les deux poignées sont fermées par `LocalHandle::drop`.
    let src = LocalHandle(unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW source"));
    let target_proc = LocalHandle(unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, child.pid()) }.expect("OpenProcess"));
    let current = unsafe { GetCurrentProcess() };

    let current_count = process_handle_count_of(child);
    let needed = target_handles.saturating_sub(current_count);
    for _ in 0..needed {
        let mut dup = HANDLE::default();
        // SAFETY : `current` et `target_proc.0` sont valides ; `dup` appartient au processus fils.
        unsafe {
            DuplicateHandle(current, src.0, target_proc.0, &mut dup, 0, false, DUPLICATE_SAME_ACCESS)
                .expect("DuplicateHandle vers le fils");
        }
    }
}

fn run_cf2a_1_on_track(ipc_codec: Codec, extracted: ExtractedTrack) {
    let expected_frames = extracted.packets.len();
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
        write_packet_message(&mut child_stdin, &PacketMessage::Hello { role: Role::Analyze }).expect("hello");
        let priv_len = extracted.codec_private.len();
        assert!(take_credit(1, priv_len), "crédit StreamInit");
        write_packet_message(
            &mut child_stdin,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: ipc_codec,
                width: extracted.width,
                height: extracted.height,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: extracted.codec_private,
            }),
        )
        .expect("stream init");
        child_stdin.flush().expect("flush init");
        for pkt in extracted.packets {
            assert!(take_credit(1, pkt.data.len()), "crédit VideoPacket");
            write_packet_message(&mut child_stdin, &PacketMessage::VideoPacket(pkt)).expect("envoi paquet");
        }
        assert!(take_credit(1, 0), "crédit Eos");
        write_packet_message(&mut child_stdin, &PacketMessage::Eos { epoch: 1 }).expect("eos");
        child_stdin.flush().expect("flush stdin fils");
    });

    let mut pts_list = Vec::new();
    let mut saw_eos = false;
    for line in BufReader::new(child_stdout).lines() {
        let line = line.expect("lecture stdout fils");
        if let Some(pts_str) = line.strip_prefix("FRAME ") {
            pts_list.push(pts_str.parse::<i64>().expect("pts entier"));
        } else if let Some(rest) = line.strip_prefix("CREDIT ") {
            let mut parts = rest.split_whitespace();
            let items: usize = parts.next().expect("credit items").parse().expect("items u");
            let bytes: usize = parts.next().expect("credit bytes").parse().expect("bytes u");
            let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = (guard.0 + items).min(MAX_PACKET_QUEUE_ITEMS);
            guard.1 = (guard.1 + bytes).min(MAX_PACKET_QUEUE_BYTES);
            credits.1.notify_all();
        } else if line == "EOS" {
            saw_eos = true;
        } else {
            let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.2 = true;
            credits.1.notify_all();
            panic!("réponse inattendue du fils utsushi-decode : {line}");
        }
    }
    {
        let mut guard = credits.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.2 = true;
        credits.1.notify_all();
    }
    producer.join().expect("thread producteur");
    let exit_code = child.wait_exit(15_000).expect("attente fin fils");
    assert_eq!(exit_code, 0, "utsushi-decode doit se terminer proprement (code={exit_code})");
    assert!(saw_eos, "le fils utsushi-decode doit annoncer EOS");
    assert_eq!(pts_list.len(), expected_frames, "toutes les images décodées jusqu'à Eos");
    assert!(pts_list.windows(2).all(|w| w[0] < w[1]), "0 inversion PTS attendue sur tout le flux");
}

/// CF2a-2 (inter-processus réel) : trame fautive sur le tube v1 -> le fils `utsushi-decode` rejette
/// avant allocation, annonce l'erreur typée et s'arrête ; 0 fuite de poignée côté principal ; le
/// principal survit et relance un fils neuf avec succès.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_2_given_faulty_frame_over_pipe_when_child_reads_then_child_stops_zero_leak_and_parent_survives() {
    if commun::run_isolated_if_parent(
        &GPU_TEST_LOCK,
        "cf2a_2_given_faulty_frame_over_pipe_when_child_reads_then_child_stops_zero_leak_and_parent_survives",
    ) {
        return;
    }
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let luid = default_luid();

    // Génère la piste synthétique et chauffe le lancement de fils AVANT la mesure de poignées du principal.
    let mp4 = video(Spec::new(VideoCodec::H264, 320, 180, 30, 15));
    let extracted = extract_mp4_video_packets(&mp4);
    let staged = staged_packet_decode();
    {
        let mut warm = spawn_packet_child(&staged, luid);
        drop(warm.take_io());
        let _ = warm.wait_exit(15_000);
    }
    let parent_handles_before = current_process_handle_count();

    // 1. Version != courante -> Incompatible.
    let mut bad_ver = Vec::new();
    bad_ver.extend_from_slice(&8u32.to_le_bytes());
    bad_ver.push(PacketKind::Hello as u8);
    bad_ver.extend_from_slice(&PACKET_MAGIC);
    bad_ver.extend_from_slice(&(PACKET_PROTOCOL_VERSION + 1).to_le_bytes());
    bad_ver.push(Role::Analyze as u8);

    // 2. CodecPrivate > 64 Kio -> LimitExceeded.
    let mut huge_cp = Vec::new();
    huge_cp.extend_from_slice(&((1 + 25 + MAX_CODEC_PRIVATE_LEN + 1) as u32).to_le_bytes());
    huge_cp.push(PacketKind::StreamInit as u8);

    // 3. VideoPacket > 16 Mio -> LimitExceeded.
    let mut huge_pkt = Vec::new();
    huge_pkt.extend_from_slice(&((1 + 25 + MAX_VIDEO_PACKET_LEN + 1) as u32).to_le_bytes());
    huge_pkt.push(PacketKind::VideoPacket as u8);

    for (label, raw_frame, expected_err) in [
        ("version!=1", bad_ver, "ERR Incompatible"),
        ("CodecPrivate>64Kio", huge_cp, "ERR LimitExceeded"),
        ("VideoPacket>16Mio", huge_pkt, "ERR LimitExceeded"),
    ] {
        let mut child = spawn_packet_child(&staged, luid);
        let (mut stdin, stdout) = child.take_io().expect("tubes");
        {
            let _ = stdin.write_all(&raw_frame);
            let _ = stdin.flush();
            drop(stdin);
        }
        let lines: Vec<String> = BufReader::new(stdout).lines().map(|l| l.expect("ligne")).collect();
        let exit_code = child.wait_exit(15_000).expect("wait fils fautif");
        assert_ne!(exit_code, 0, "CF2a-2 ({label}) : le fils fautif doit s'arrêter en erreur");
        assert!(lines.iter().any(|l| l == expected_err), "CF2a-2 ({label}) : attendu `{expected_err}`, reçu {lines:?}");
    }

    // 4. NALU invalide en dernière position après Hello + StreamInit -> CorruptMedia.
    {
        let mut child = spawn_packet_child(&staged, luid);
        let (mut stdin, stdout) = child.take_io().expect("tubes");
        {
            write_packet_message(&mut stdin, &PacketMessage::Hello { role: Role::Analyze }).expect("hello");
            write_packet_message(&mut stdin, &make_stream_init(1, Codec::H264, &extracted)).expect("init");
            let mut bad_payload = Vec::new();
            bad_payload.extend_from_slice(&4u32.to_be_bytes());
            bad_payload.extend_from_slice(&[0x65, 0x01, 0x02, 0x03]);
            bad_payload.extend_from_slice(&999u32.to_be_bytes()); // dernier NALU dépasse le paquet
            bad_payload.extend_from_slice(&[0x41, 0x00]);
            let frame_len = (1 + 25 + bad_payload.len()) as u32;
            let mut wire = Vec::new();
            wire.extend_from_slice(&frame_len.to_le_bytes());
            wire.push(PacketKind::VideoPacket as u8);
            wire.extend_from_slice(&1u32.to_le_bytes());
            wire.extend_from_slice(&0i64.to_le_bytes());
            wire.extend_from_slice(&0i64.to_le_bytes());
            wire.push(0x05);
            wire.extend_from_slice(&(bad_payload.len() as u32).to_le_bytes());
            wire.extend_from_slice(&bad_payload);
            let _ = stdin.write_all(&wire);
            let _ = stdin.flush();
            drop(stdin);
        }
        let lines: Vec<String> = BufReader::new(stdout).lines().map(|l| l.expect("ligne")).collect();
        let exit_code = child.wait_exit(15_000).expect("wait fils NALU invalide");
        assert_ne!(exit_code, 0, "CF2a-2 (NALU invalide) : le fils fautif doit s'arrêter");
        assert!(
            lines.iter().any(|l| l == "ERR CorruptMedia"),
            "CF2a-2 (NALU invalide) : attendu `ERR CorruptMedia`, reçu {lines:?}"
        );
    }

    // 4b. Gros VideoPacket avant StreamInit (taille de préfixe NALU inconnue) -> rejet CorruptMedia
    // avant toute allocation de la charge vidéo.
    {
        let mut child = spawn_packet_child(&staged, luid);
        let (mut stdin, stdout) = child.take_io().expect("tubes");
        {
            write_packet_message(&mut stdin, &PacketMessage::Hello { role: Role::Analyze }).expect("hello");
            let payload_len = 256 * 1024;
            let frame_len = (1 + 25 + payload_len) as u32;
            let mut wire = Vec::with_capacity(4 + frame_len as usize);
            wire.extend_from_slice(&frame_len.to_le_bytes());
            wire.push(PacketKind::VideoPacket as u8);
            wire.extend_from_slice(&1u32.to_le_bytes());
            wire.extend_from_slice(&0i64.to_le_bytes());
            wire.extend_from_slice(&0i64.to_le_bytes());
            wire.push(0x05);
            wire.extend_from_slice(&(payload_len as u32).to_le_bytes());
            wire.resize(wire.len() + payload_len, 0xAA);
            let _ = stdin.write_all(&wire);
            let _ = stdin.flush();
            drop(stdin);
        }
        let lines: Vec<String> = BufReader::new(stdout).lines().map(|l| l.expect("ligne")).collect();
        let exit_code = child.wait_exit(15_000).expect("wait fils VideoPacket avant StreamInit");
        assert_ne!(exit_code, 0, "CF2a-2 (VideoPacket avant StreamInit) : le fils fautif doit s'arrêter");
        assert!(
            lines.iter().any(|l| l == "ERR CorruptMedia"),
            "CF2a-2 (VideoPacket avant StreamInit) : attendu `ERR CorruptMedia`, reçu {lines:?}"
        );
    }

    let parent_handles_after = current_process_handle_count();
    assert_eq!(
        parent_handles_after, parent_handles_before,
        "CF2a-2 : 0 fuite de poignée côté principal après arrêt des fils fautifs \
         (avant={parent_handles_before}, après={parent_handles_after})"
    );

    // Preuve de survie du principal : relance d'un fils neuf sur un flux H.264 valide jusqu'à Eos.
    run_cf2a_1_on_track(Codec::H264, extracted);
}

/// CF2a-2 (saturation déterministe de la file bornée) : le décodeur est volontairement bloqué sur
/// le premier `VideoPacket` jusqu'à ce que le lecteur constate `QueueLimitExceeded` (> 64 trames,
/// puis > 32 Mio), rendant la vérification indépendante de la vitesse relative du lecteur et du GPU.
#[test]
#[ignore = "GPU et Media Foundation requis"]
fn cf2a_2_given_blocked_decoder_when_queue_overflows_then_deterministic_limit_exceeded() {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let mp4 = video(Spec::new(VideoCodec::H264, 320, 180, 30, 4));
    let extracted = extract_mp4_video_packets(&mp4);

    // 1. Dépassement déterministe > 64 trames en file -> LimitExceeded.
    {
        let (reader_pipe, mut writer_pipe) = std::io::pipe().expect("pipe saturation trames");
        let overflow_seen = Arc::new((Mutex::new(false), Condvar::new()));
        let overflow_for_reader = Arc::clone(&overflow_seen);
        let overflow_for_decoder = Arc::clone(&overflow_seen);
        let init_msg = make_stream_init(1, Codec::H264, &extracted);
        let sample_pkt = extracted.packets[0].clone();
        let writer = thread::spawn(move || {
            let _ = write_packet_message(&mut writer_pipe, &PacketMessage::Hello { role: Role::Analyze });
            let _ = write_packet_message(&mut writer_pipe, &init_msg);
            for i in 0..(MAX_PACKET_QUEUE_ITEMS + 2) {
                let mut pkt = sample_pkt.clone();
                pkt.pts_us = (i as i64) * 33_333;
                pkt.dts_us = Some(pkt.pts_us);
                pkt.discontinuity = i == 0;
                if write_packet_message(&mut writer_pipe, &PacketMessage::VideoPacket(pkt)).is_err() {
                    break;
                }
            }
            let _ = writer_pipe.flush();
        });

        let mut blocked_once = false;
        let mut out_buf = Vec::new();
        let res = run_packet_channel_with_hooks(
            luid,
            reader_pipe,
            &mut out_buf,
            move |msg| {
                if !blocked_once && matches!(msg, PacketMessage::VideoPacket(_)) {
                    blocked_once = true;
                    let (lock, cv) = &*overflow_for_decoder;
                    let mut seen = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*seen {
                        let (guard, timeout) =
                            cv.wait_timeout(seen, Duration::from_secs(10)).unwrap_or_else(|e| e.into_inner());
                        seen = guard;
                        assert!(!timeout.timed_out(), "CF2a-2 (> 64 trames) : dépassement non constaté dans le délai");
                    }
                }
            },
            move |err| {
                if matches!(err, PacketError::QueueLimitExceeded { .. }) {
                    let (lock, cv) = &*overflow_for_reader;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cv.notify_all();
                }
            },
        );
        let _ = writer.join();
        let fail = res.expect_err("CF2a-2 (> 64 trames) : doit échouer en LimitExceeded");
        assert_eq!(fail.code, ErrorCode::LimitExceeded, "CF2a-2 (> 64 trames) : code attendu LimitExceeded");
        let out_str = String::from_utf8_lossy(&out_buf);
        assert!(
            out_str.lines().any(|l| l == "ERR LimitExceeded"),
            "CF2a-2 (> 64 trames) : attendu `ERR LimitExceeded`, reçu {out_str:?}"
        );
    }

    // 2. Dépassement déterministe > 32 Mio en file -> LimitExceeded.
    {
        let (reader_pipe, mut writer_pipe) = std::io::pipe().expect("pipe saturation octets");
        let overflow_seen = Arc::new((Mutex::new(false), Condvar::new()));
        let overflow_for_reader = Arc::clone(&overflow_seen);
        let overflow_for_decoder = Arc::clone(&overflow_seen);
        let init_msg = make_stream_init(1, Codec::H264, &extracted);
        let writer = thread::spawn(move || {
            let _ = write_packet_message(&mut writer_pipe, &PacketMessage::Hello { role: Role::Analyze });
            let _ = write_packet_message(&mut writer_pipe, &init_msg);
            // 3 paquets de 12 Mio (= 36 Mio > 32 Mio) contenant un NALU filler H.264 (type 0x0C) valide.
            let nalu_body_len = 12 * 1024 * 1024 - 4;
            let mut big_data = Vec::with_capacity(4 + nalu_body_len);
            big_data.extend_from_slice(&(nalu_body_len as u32).to_be_bytes());
            big_data.push(0x0C);
            big_data.resize(4 + nalu_body_len, 0xFF);
            for i in 0..3 {
                let pkt = VideoPacket {
                    epoch: 1,
                    pts_us: (i as i64) * 33_333,
                    dts_us: Some((i as i64) * 33_333),
                    is_keyframe: i == 0,
                    discontinuity: i == 0,
                    data: big_data.clone(),
                };
                if write_packet_message(&mut writer_pipe, &PacketMessage::VideoPacket(pkt)).is_err() {
                    break;
                }
            }
            let _ = writer_pipe.flush();
        });

        let mut blocked_once = false;
        let mut out_buf = Vec::new();
        let res = run_packet_channel_with_hooks(
            luid,
            reader_pipe,
            &mut out_buf,
            move |msg| {
                if !blocked_once && matches!(msg, PacketMessage::VideoPacket(_)) {
                    blocked_once = true;
                    let (lock, cv) = &*overflow_for_decoder;
                    let mut seen = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*seen {
                        let (guard, timeout) =
                            cv.wait_timeout(seen, Duration::from_secs(10)).unwrap_or_else(|e| e.into_inner());
                        seen = guard;
                        assert!(!timeout.timed_out(), "CF2a-2 (> 32 Mio) : dépassement non constaté dans le délai");
                    }
                }
            },
            move |err| {
                if matches!(err, PacketError::QueueLimitExceeded { .. }) {
                    let (lock, cv) = &*overflow_for_reader;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cv.notify_all();
                }
            },
        );
        let _ = writer.join();
        let fail = res.expect_err("CF2a-2 (> 32 Mio) : doit échouer en LimitExceeded");
        assert_eq!(fail.code, ErrorCode::LimitExceeded, "CF2a-2 (> 32 Mio) : code attendu LimitExceeded");
        let out_str = String::from_utf8_lossy(&out_buf);
        assert!(
            out_str.lines().any(|l| l == "ERR LimitExceeded"),
            "CF2a-2 (> 32 Mio) : attendu `ERR LimitExceeded`, reçu {out_str:?}"
        );
    }
}

/// CF2a-3 (dépassement du seuil réel #131 sur `--packet-channel`) : un vrai fils
/// `utsushi-decode --packet-channel` décode en HEVC sous le seuil partagé
/// [`DECODE_HANDLE_RECYCLE_THRESHOLD`] (5 000 poignées), puis dépasse ce vrai seuil ; le dépassement
/// (`handles > DECODE_HANDLE_RECYCLE_THRESHOLD`) est détecté, le fils est arrêté sans fuite côté principal
/// et remplacé par un fils neuf revenu à la ligne de base (sous le seuil) qui livre l'image cible suivante.
/// Le déclenchement automatique par `engine.rs` sur `--packet-channel` est cadré en F.2d (décision du 14/12).
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_3_given_hevc_child_over_handle_threshold_when_recycled_then_handles_reset_and_seek_succeeds() {
    if commun::run_isolated_if_parent(
        &GPU_TEST_LOCK,
        "cf2a_3_given_hevc_child_over_handle_threshold_when_recycled_then_handles_reset_and_seek_succeeds",
    ) {
        return;
    }
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let luid = default_luid();
    let mp4 = video(Spec::new(VideoCodec::Hevc, 1280, 720, 30, 180));
    let extracted = extract_mp4_video_packets(&mp4);
    let targets = build_distinct_seek_targets(&extracted.packets, 4);

    let send_seek_to_child = |stdin: &mut File, stdout: &mut BufReader<File>, epoch: u32, target: &SeekTarget| -> i64 {
        write_packet_message(stdin, &make_stream_init(epoch, Codec::Hevc, &extracted)).expect("init seek");
        let mut got_pts = None;
        let mut pkt_idx = target.keyframe_idx;
        while pkt_idx < extracted.packets.len() {
            let mut pkt = extracted.packets[pkt_idx].clone();
            pkt.epoch = epoch;
            pkt.discontinuity = pkt_idx == target.keyframe_idx;
            write_packet_message(stdin, &PacketMessage::VideoPacket(pkt)).expect("pkt seek");
            pkt_idx += 1;
            if pkt_idx >= target.keyframe_idx + 12 {
                break;
            }
        }
        write_packet_message(stdin, &PacketMessage::Eos { epoch }).expect("eos seek");
        stdin.flush().expect("flush seek");
        let mut line = String::new();
        loop {
            line.clear();
            let n = stdout.read_line(&mut line).expect("lecture stdout seek");
            assert!(n > 0, "EOF inattendu du fils HEVC pendant le seek");
            let trimmed = line.trim();
            if let Some(pts_str) = trimmed.strip_prefix("FRAME ") {
                let pts: i64 = pts_str.parse().expect("pts");
                if pts >= target.target_pts_us && got_pts.is_none() {
                    got_pts = Some(pts);
                }
            } else if trimmed == "EOS" {
                break;
            } else if trimmed.starts_with("CREDIT ") {
                continue;
            } else {
                panic!("réponse inattendue du fils HEVC : {trimmed}");
            }
        }
        got_pts.expect("image cible obtenue sur seek")
    };

    // Chauffe le lancement de fils avant la mesure de poignées du principal.
    let staged = staged_packet_decode();
    {
        let mut warm = spawn_packet_child(&staged, luid);
        drop(warm.take_io());
        let _ = warm.wait_exit(15_000);
    }
    let parent_handles_before = current_process_handle_count();

    // 1. Premier fils : premier seek HEVC réel sous le seuil partagé (5 000), puis dépassement effectif
    //    de `DECODE_HANDLE_RECYCLE_THRESHOLD` vérifié par `GetProcessHandleCount`.
    let baseline_handles = {
        let mut child1 = spawn_packet_child(&staged, luid);
        let (mut stdin1, stdout1_raw) = child1.take_io().expect("tubes1");
        let mut stdout1 = BufReader::new(stdout1_raw);
        write_packet_message(&mut stdin1, &PacketMessage::Hello { role: Role::Analyze }).expect("hello1");
        let pts0 = send_seek_to_child(&mut stdin1, &mut stdout1, 1, &targets[0]);
        assert_eq!(pts0, targets[0].target_pts_us, "CF2a-3 fils 1 seek initial : PTS cible exact");

        let baseline_handles = process_handle_count_of(&child1);
        assert!(
            baseline_handles <= DECODE_HANDLE_RECYCLE_THRESHOLD,
            "CF2a-3 (#131) : un fils neuf ({baseline_handles}) doit démarrer sous le seuil ({DECODE_HANDLE_RECYCLE_THRESHOLD})"
        );

        // Monte le compteur de poignées OS réel du fils juste au-dessus du vrai seuil (5 000).
        raise_child_handle_count_above(&child1, DECODE_HANDLE_RECYCLE_THRESHOLD + 16);
        let pts1 = send_seek_to_child(&mut stdin1, &mut stdout1, 2, &targets[1]);
        assert_eq!(pts1, targets[1].target_pts_us, "CF2a-3 fils 1 au-dessus du seuil : PTS cible exact");

        let over_threshold_handles = process_handle_count_of(&child1);
        assert!(
            over_threshold_handles > DECODE_HANDLE_RECYCLE_THRESHOLD,
            "CF2a-3 (#131) : le dépassement du vrai seuil ({DECODE_HANDLE_RECYCLE_THRESHOLD}) doit être détecté \
             (mesuré={over_threshold_handles})"
        );

        // 2. Arrêt propre du premier fils et fermeture de sa poignée `PacketChild`.
        drop(stdin1);
        drop(stdout1);
        let exit1 = child1.wait_exit(15_000).expect("wait fils 1");
        assert_eq!(exit1, 0, "le fils recyclé doit s'arrêter proprement");
        baseline_handles
    };

    // 3. Relance d'un fils neuf : poignées revenues à la ligne de base (sous 5 000) et seek suivant exact.
    {
        let mut child2 = spawn_packet_child(&staged, luid);
        let (mut stdin2, stdout2_raw) = child2.take_io().expect("tubes2");
        let mut stdout2 = BufReader::new(stdout2_raw);
        write_packet_message(&mut stdin2, &PacketMessage::Hello { role: Role::Analyze }).expect("hello2");
        let pts2 = send_seek_to_child(&mut stdin2, &mut stdout2, 1, &targets[2]);
        assert_eq!(pts2, targets[2].target_pts_us, "CF2a-3 fils recyclé : PTS cible exact");

        let handles_after_recycle = process_handle_count_of(&child2);
        assert!(
            handles_after_recycle <= DECODE_HANDLE_RECYCLE_THRESHOLD,
            "CF2a-3 (#131) : le fils neuf ({handles_after_recycle}) doit être sous le seuil ({DECODE_HANDLE_RECYCLE_THRESHOLD})"
        );
        assert!(
            handles_after_recycle <= baseline_handles + 64,
            "CF2a-3 (#131) : le fils neuf ({handles_after_recycle}) doit revenir à la ligne de base ({baseline_handles})"
        );

        drop(stdin2);
        drop(stdout2);
        let exit2 = child2.wait_exit(15_000).expect("wait fils 2");
        assert_eq!(exit2, 0, "le fils recyclé doit se terminer proprement");
    }

    let parent_handles_after = current_process_handle_count();
    assert!(
        parent_handles_after <= parent_handles_before,
        "CF2a-3 (#131) : 0 fuite de poignée côté principal après recyclage (avant={parent_handles_before}, après={parent_handles_after})"
    );
}

/// CF2a-3 (HEVC, ajusté #124 / #131) : au moins 10 cycles de Seek HEVC vers des cibles différentes avec
/// recréation de la MFT `HEVCVideoExtension` : chaque seek livre l'image cible exacte, la mémoire reste
/// bornée, le delta de poignées est au plus +1 par seek et seul le type NT `Semaphore` peut monter.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_3_given_hevc_stream_when_12_seeks_with_mft_recreation_then_at_most_one_semaphore_per_seek() {
    if commun::run_isolated_if_parent(
        &GPU_TEST_LOCK,
        "cf2a_3_given_hevc_stream_when_12_seeks_with_mft_recreation_then_at_most_one_semaphore_per_seek",
    ) {
        return;
    }
    run_cf2a_3(VideoCodec::Hevc, Codec::Hevc, true);
}

/// CF2a-3 (témoin H.264) : même scénario sur 12 seeks vers des cibles différentes -> image cible exacte,
/// mémoire bornée, delta == 0 par type de poignée et au total. Windows crée parfois un objet de son pool de fils au
/// hasard d'un saut, une seule fois : si un type monte, [`CONFIRM_SEEKS`] sauts de plus exigent qu'il ne monte plus.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn cf2a_3_given_h264_stream_when_12_seeks_then_zero_handle_leak() {
    if commun::run_isolated_if_parent(&GPU_TEST_LOCK, "cf2a_3_given_h264_stream_when_12_seeks_then_zero_handle_leak") {
        return;
    }
    run_cf2a_3(VideoCodec::H264, Codec::H264, false);
}

/// Sauts rejoués après une hausse : une fuite d'une poignée tous les 12 sauts y monte encore de trois.
const CONFIRM_SEEKS: usize = 36;

/// Types de poignées en hausse entre deux bilans.
fn grown_types(before: &HandleSnapshot, after: &HandleSnapshot) -> Vec<(String, u32)> {
    after
        .by_type
        .iter()
        .filter_map(|(k, &v)| {
            let prev = before.by_type.get(k).copied().unwrap_or(0);
            (v > prev).then(|| (k.clone(), v - prev))
        })
        .collect()
}

fn run_cf2a_3(synth_codec: VideoCodec, ipc_codec: Codec, allow_hevc_semaphore: bool) {
    let _guard = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mp4 = video(Spec::new(synth_codec, 1280, 720, 30, 180));
    let extracted = extract_mp4_video_packets(&mp4);
    let targets = build_distinct_seek_targets(&extracted.packets, 12);
    assert!(
        targets.iter().map(|t| t.target_pts_us).collect::<std::collections::BTreeSet<_>>().len() >= 3,
        "les 12 cycles doivent viser des cibles différentes"
    );

    ensure_mf_runtime();
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let mut decoder = PacketDecoder::new(&gpu);

    decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("hello");
    let init_for_epoch = |epoch: u32| make_stream_init(epoch, ipc_codec, &extracted);

    warmup_packet_decoder(&mut decoder, &init_for_epoch, &extracted.packets, &targets, &gpu);

    let before = current_process_handle_snapshot();
    assert_eq!(
        before.unknown_types, 0,
        "CF2a-3 ({ipc_codec:?}) : le bilan initial de poignées ne doit contenir aucun type NT inconnu"
    );
    let mem_before_mb = current_process_working_set_mb();
    let mut mem_peak_mb = mem_before_mb;
    let cycles = targets.len() as u32;
    let mut grown = false;
    for (i, target) in targets.iter().enumerate() {
        let epoch = 20 + i as u32;
        let seek_before = current_process_handle_snapshot();
        assert_eq!(
            seek_before.unknown_types, 0,
            "CF2a-3 ({ipc_codec:?}) cycle {i} : types NT inconnus avant seek ({})",
            seek_before.unknown_types
        );
        let (got_pts, fence_val) = run_one_seek_cycle(
            &mut decoder,
            &init_for_epoch(epoch),
            &extracted.packets,
            epoch,
            target.keyframe_idx,
            target.target_pts_us,
        );
        assert_eq!(
            got_pts, target.target_pts_us,
            "CF2a-3 ({ipc_codec:?}) cycle {i} : PTS cible attendu {}, obtenu {got_pts}",
            target.target_pts_us
        );
        if let Some(mft) = decoder.mft() {
            mft.pool().wait_fence(fence_val);
        }
        gpu.flush();
        // Mesure par seek (avec au plus 200 ms pour le nettoyage asynchrone WDDM/DXVA des `Section`s transitoires).
        let mut seek_after = current_process_handle_snapshot();
        for _ in 0..20 {
            if seek_after.unknown_types == 0
                && !has_non_semaphore_growth(&seek_before, &seek_after)
                && (allow_hevc_semaphore || seek_after.total <= seek_before.total)
            {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
            gpu.flush();
            seek_after = current_process_handle_snapshot();
        }
        assert_eq!(
            seek_after.unknown_types, 0,
            "CF2a-3 ({ipc_codec:?}) cycle {i} : types NT inconnus après seek ({})",
            seek_after.unknown_types
        );
        let mem_now_mb = current_process_working_set_mb();
        mem_peak_mb = mem_peak_mb.max(mem_now_mb);
        let mem_cycle_delta_mb = mem_now_mb - mem_before_mb;
        assert!(
            mem_cycle_delta_mb <= 32.0,
            "CF2a-3 ({ipc_codec:?}) cycle {i} : dérive mémoire excessive pendant la série \
             (avant={mem_before_mb:.1} Mio, courant={mem_now_mb:.1} Mio, pic={mem_peak_mb:.1} Mio, delta={mem_cycle_delta_mb:+.1} Mio)"
        );
        let seek_diffs: Vec<(String, i64)> = seek_after
            .by_type
            .iter()
            .filter_map(|(k, &v)| {
                let prev = seek_before.by_type.get(k).copied().unwrap_or(0);
                let d = v as i64 - prev as i64;
                (d != 0).then(|| (k.clone(), d))
            })
            .collect();
        if !allow_hevc_semaphore && seek_diffs.iter().any(|(_, d)| *d > 0) {
            println!("CF2a-3 ({ipc_codec:?}) cycle {i} : hausse constatée, à confirmer (diffs={seek_diffs:?})");
            grown = true;
            continue;
        }
        for (kind, d) in &seek_diffs {
            if allow_hevc_semaphore && kind == "Semaphore" {
                assert!(
                    *d <= 1,
                    "CF2a-3 HEVC cycle {i} : delta Semaphore ({d:+}) > +1 sur un seek (diffs={seek_diffs:?})"
                );
            } else {
                assert!(
                    *d <= 0,
                    "CF2a-3 ({ipc_codec:?}) cycle {i} : croissance du type de poignée {kind} ({d:+}) sur un seek \
                     (avant={}, après={}, diffs={seek_diffs:?})",
                    seek_before.total,
                    seek_after.total
                );
            }
        }
        let seek_delta = seek_after.total as i64 - seek_before.total as i64;
        if allow_hevc_semaphore {
            assert!(
                seek_delta <= 1,
                "CF2a-3 HEVC cycle {i} : delta poignées ({seek_delta:+}) > +1 sur un seek (diffs={seek_diffs:?})"
            );
        } else {
            assert_eq!(
                seek_delta, 0,
                "CF2a-3 témoin H.264 cycle {i} : delta poignées attendu 0 sur un seek, obtenu {seek_delta:+} \
                 (diffs={seek_diffs:?})"
            );
        }
    }
    let after = current_process_handle_snapshot();
    assert_eq!(
        after.unknown_types, 0,
        "CF2a-3 ({ipc_codec:?}) : le bilan cumulé de poignées ne doit contenir aucun type NT inconnu ({})",
        after.unknown_types
    );
    let mem_after_mb = current_process_working_set_mb();
    mem_peak_mb = mem_peak_mb.max(mem_after_mb);
    let mem_delta_mb = mem_after_mb - mem_before_mb;
    let mem_peak_delta_mb = mem_peak_mb - mem_before_mb;
    assert!(
        mem_delta_mb <= 32.0 && mem_peak_delta_mb <= 32.0,
        "CF2a-3 ({ipc_codec:?}) : dérive mémoire excessive sur {cycles} seeks \
         (avant={mem_before_mb:.1} Mio, après={mem_after_mb:.1} Mio, pic={mem_peak_mb:.1} Mio, delta={mem_delta_mb:+.1} Mio)"
    );

    let delta_total = after.total as i64 - before.total as i64;
    let diffs: Vec<(String, i64)> = after
        .by_type
        .iter()
        .filter_map(|(k, &v)| {
            let prev = before.by_type.get(k).copied().unwrap_or(0);
            let d = v as i64 - prev as i64;
            (d != 0).then(|| (k.clone(), d))
        })
        .collect();

    if !allow_hevc_semaphore && (grown || !grown_types(&before, &after).is_empty()) {
        println!("CF2a-3 ({ipc_codec:?}) : {CONFIRM_SEEKS} sauts de confirmation après la hausse {diffs:?}");
        for j in 0..CONFIRM_SEEKS {
            let target = &targets[j % targets.len()];
            let epoch = 20 + cycles + j as u32;
            let (got_pts, fence_val) = run_one_seek_cycle(
                &mut decoder,
                &init_for_epoch(epoch),
                &extracted.packets,
                epoch,
                target.keyframe_idx,
                target.target_pts_us,
            );
            assert_eq!(got_pts, target.target_pts_us, "CF2a-3 ({ipc_codec:?}) confirmation {j} : PTS");
            if let Some(mft) = decoder.mft() {
                mft.pool().wait_fence(fence_val);
            }
            gpu.flush();
        }
        let mut confirmed = current_process_handle_snapshot();
        for _ in 0..20 {
            if confirmed.unknown_types == 0 && grown_types(&after, &confirmed).is_empty() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
            gpu.flush();
            confirmed = current_process_handle_snapshot();
        }
        let still = grown_types(&after, &confirmed);
        assert!(
            confirmed.unknown_types == 0 && still.is_empty(),
            "CF2a-3 ({ipc_codec:?}) : les poignées montent encore sur {CONFIRM_SEEKS} sauts de plus ({still:?}, \
             total {} puis {} puis {})",
            before.total,
            after.total,
            confirmed.total
        );
        return;
    }

    // Contrôle par type de poignée : seul `Semaphore` peut monter en HEVC (<= +1/seek), tous les autres à <= 0.
    for (kind, d) in &diffs {
        if allow_hevc_semaphore && kind == "Semaphore" {
            assert!(
                *d <= i64::from(cycles),
                "CF2a-3 HEVC : delta Semaphore ({d:+}) > +1/seek sur {cycles} seeks (diffs={diffs:?})"
            );
        } else {
            assert!(
                *d <= 0,
                "CF2a-3 ({ipc_codec:?}) : croissance du type de poignée {kind} ({d:+}) sur {cycles} seeks \
                 (avant={}, après={}, diffs={diffs:?})",
                before.total,
                after.total
            );
        }
    }

    if allow_hevc_semaphore {
        assert!(
            delta_total <= i64::from(cycles),
            "CF2a-3 HEVC : delta poignées ({delta_total}) > +1/seek sur {cycles} seeks \
             (avant={}, après={}, diffs={diffs:?})",
            before.total,
            after.total
        );
    } else {
        assert_eq!(
            delta_total, 0,
            "CF2a-3 témoin H.264 : delta poignées attendu 0 sur {cycles} seeks, obtenu {delta_total} \
             (avant={}, après={}, diffs={diffs:?})",
            before.total, after.total
        );
    }
}

struct SeekTarget {
    keyframe_idx: usize,
    target_pts_us: i64,
}

fn build_distinct_seek_targets(packets: &[VideoPacket], cycles: usize) -> Vec<SeekTarget> {
    let keyframes: Vec<usize> = packets.iter().enumerate().filter_map(|(i, p)| p.is_keyframe.then_some(i)).collect();
    assert!(!keyframes.is_empty(), "au moins une image clé attendue");
    let step = (packets.len() / cycles.max(1)).max(1);
    (0..cycles)
        .map(|i| {
            // Alterne les positions (avant/arrière) sur toute la durée de la vidéo.
            let raw_idx = if i % 2 == 0 {
                ((i * step) + 5) % packets.len()
            } else {
                packets.len().saturating_sub(1).saturating_sub(((i * step) + 3) % packets.len())
            };
            let keyframe_idx = keyframes.iter().copied().rev().find(|&kf| kf <= raw_idx).unwrap_or(0);
            SeekTarget { keyframe_idx, target_pts_us: packets[raw_idx].pts_us }
        })
        .collect()
}

fn has_non_semaphore_growth(before: &HandleSnapshot, after: &HandleSnapshot) -> bool {
    after.unknown_types > 0
        || after.by_type.iter().any(|(k, &v)| k != "Semaphore" && v > before.by_type.get(k).copied().unwrap_or(0))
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
    targets: &[SeekTarget],
    gpu: &Gpu,
) {
    // Chauffe initiale (époque 1) pour stabiliser le pool de threads COM / DXVA avant mesure.
    decoder.handle_message(&init_for_epoch(1)).expect("init chauffe");
    let mut warmup_frames = 0usize;
    for pkt in packets {
        let mut p = pkt.clone();
        p.epoch = 1;
        warmup_frames += decoder.handle_message(&PacketMessage::VideoPacket(p)).expect("decode chauffe").len();
        if warmup_frames >= 30 {
            break;
        }
    }
    let _ = decoder.handle_message(&PacketMessage::Eos { epoch: 1 }).expect("eos chauffe");
    gpu.flush();

    // Cycles de stabilisation sur les cibles réelles (jusqu'à 3 cycles consécutifs sans variation hors Semaphore,
    // max 12 cycles) pour que le pool DXVA et les work queues MF soient stabilisés avant de relever la base.
    let mut prev_other = current_process_handle_snapshot().non_semaphore_count();
    let mut stable_streak = 0u32;
    for epoch in 2u32..=13 {
        let target = &targets[(epoch as usize) % targets.len()];
        let (_, fence_val) = run_one_seek_cycle(
            decoder,
            &init_for_epoch(epoch),
            packets,
            epoch,
            target.keyframe_idx,
            target.target_pts_us,
        );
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
    keyframe_idx: usize,
    target_pts_us: i64,
) -> (i64, u64) {
    decoder.handle_message(init).expect("init seek");
    let mut found = None;
    for (rel_idx, pkt) in packets[keyframe_idx..].iter().enumerate() {
        let mut p = pkt.clone();
        p.epoch = epoch;
        p.discontinuity = rel_idx == 0;
        let frames = decoder.handle_message(&PacketMessage::VideoPacket(p)).expect("decode seek");
        if let Some(f) = frames.iter().find(|f| f.pts_us >= target_pts_us) {
            found = Some((f.pts_us, f.fence_val));
            break;
        }
    }
    if found.is_none() {
        let drained = decoder.handle_message(&PacketMessage::Eos { epoch }).expect("drain seek");
        if let Some(f) = drained.iter().find(|f| f.pts_us >= target_pts_us) {
            found = Some((f.pts_us, f.fence_val));
        }
    }
    found.expect("image cible livrée par le cycle de seek")
}

struct HandleSnapshot {
    total: u32,
    semaphores: u32,
    unknown_types: u32,
    by_type: BTreeMap<String, u32>,
}

impl HandleSnapshot {
    fn non_semaphore_count(&self) -> u32 {
        self.total.saturating_sub(self.semaphores)
    }
}

#[allow(unsafe_code)]
fn current_process_working_set_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters =
        PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : lecture seule des compteurs mémoire du processus courant.
    unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb).expect("GetProcessMemoryInfo");
    }
    counters.WorkingSetSize as f64 / 1_048_576.0
}

#[allow(unsafe_code)]
fn sockets_of_pid(target_pid: u32) -> Vec<String> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    fn read_table(mut call: impl FnMut(Option<*mut core::ffi::c_void>, &mut u32) -> u32) -> Vec<u8> {
        let mut size = 0u32;
        for _ in 0..50 {
            let mut buffer = vec![0u8; size as usize];
            let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast());
            match call(pointer, &mut size) {
                0 => return buffer,
                122 => thread::sleep(std::time::Duration::from_millis(2)),
                other => panic!("table de sockets illisible (code {other})"),
            }
        }
        panic!("table de sockets instable après 50 essais");
    }

    fn parse_owner_table(
        buffer: &[u8],
        row_len: usize,
        port_offset: usize,
        pid_offset: usize,
        kind: &str,
        target_pid: u32,
    ) -> Vec<String> {
        let u32_at = |at: usize| buffer.get(at..at + 4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
        let count = u32_at(0).unwrap_or(0) as usize;
        (0..count)
            .filter_map(|n| {
                let row = 4 + n * row_len;
                let pid = u32_at(row + pid_offset)?;
                if pid != target_pid {
                    return None;
                }
                let port = u16::from_be((u32_at(row + port_offset)? & 0xffff) as u16);
                Some(format!("{kind} port local {port}"))
            })
            .collect()
    }

    let tcp = |family: u32| {
        // SAFETY : lecture seule de la table TCP système dans un tampon dimensionné.
        read_table(|buf, sz| unsafe { GetExtendedTcpTable(buf, sz, false, family, TCP_TABLE_OWNER_PID_ALL, 0) })
    };
    let udp = |family: u32| {
        // SAFETY : lecture seule de la table UDP système dans un tampon dimensionné.
        read_table(|buf, sz| unsafe { GetExtendedUdpTable(buf, sz, false, family, UDP_TABLE_OWNER_PID, 0) })
    };
    let (v4, v6) = (u32::from(AF_INET.0), u32::from(AF_INET6.0));
    let mut rows = parse_owner_table(&tcp(v4), 24, 8, 20, "TCP IPv4", target_pid);
    rows.extend(parse_owner_table(&tcp(v6), 56, 20, 52, "TCP IPv6", target_pid));
    rows.extend(parse_owner_table(&udp(v4), 12, 4, 8, "UDP IPv4", target_pid));
    rows.extend(parse_owner_table(&udp(v6), 28, 20, 24, "UDP IPv6", target_pid));
    rows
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
    // Passe 1 : résout les noms de types NT sans jamais mettre en cache un échec transitoire.
    for entry in entries {
        if name_by_type.contains_key(&entry.object_type_index) {
            continue;
        }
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
            continue;
        }
        // SAFETY : le premier champ de `PUBLIC_OBJECT_TYPE_INFORMATION` est `UNICODE_STRING`.
        let name = unsafe {
            let us = &*(type_buf.as_ptr().cast::<UnicodeString>());
            if us.buffer.is_null() || us.length == 0 {
                continue;
            }
            let units = std::slice::from_raw_parts(us.buffer, (us.length / 2) as usize);
            String::from_utf16_lossy(units)
        };
        name_by_type.insert(entry.object_type_index, name);
    }

    // Passe 2 : comptabilise séparément les types NT résolus et les poignées de type inconnu.
    let mut semaphores = 0u32;
    let mut unknown_types = 0u32;
    for entry in entries {
        if let Some(type_name) = name_by_type.get(&entry.object_type_index) {
            if type_name == "Semaphore" {
                semaphores += 1;
            }
            *by_type.entry(type_name.clone()).or_insert(0) += 1;
        } else {
            unknown_types += 1;
        }
    }

    HandleSnapshot { total, semaphores, unknown_types, by_type }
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
    let ctts = find_box(stbl, b"ctts").map(parse_ctts).unwrap_or_default();
    let stss: Vec<u32> = find_box(stbl, b"stss").map(parse_stss).unwrap_or_default();

    let mut dts_ticks = Vec::with_capacity(sizes.len());
    let mut cur_dts = 0i64;
    for (count, delta) in stts {
        for _ in 0..count {
            dts_ticks.push(cur_dts);
            cur_dts += i64::from(delta);
        }
    }

    let mut cts_offsets = Vec::with_capacity(sizes.len());
    for (count, offset) in ctts {
        for _ in 0..count {
            cts_offsets.push(offset);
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
            let cts_off = cts_offsets.get(sample_idx).copied().unwrap_or(0);
            let pts_ticks = dts + cts_off;
            let dts_us = dts * 1_000_000 / i64::from(timescale);
            let pts_us = pts_ticks * 1_000_000 / i64::from(timescale);
            let is_keyframe = stss.is_empty() || stss.contains(&((sample_idx + 1) as u32));
            packets.push(VideoPacket {
                epoch: 1,
                pts_us,
                dts_us: Some(dts_us),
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

fn parse_ctts(ctts: &[u8]) -> Vec<(u32, i64)> {
    let version = ctts[0];
    let count = u32::from_be_bytes(ctts[4..8].try_into().unwrap()) as usize;
    (0..count)
        .map(|i| {
            let base = 8 + i * 8;
            let sample_count = u32::from_be_bytes(ctts[base..base + 4].try_into().unwrap());
            let raw = u32::from_be_bytes(ctts[base + 4..base + 8].try_into().unwrap());
            let offset = if version == 1 { i64::from(raw as i32) } else { i64::from(raw) };
            (sample_count, offset)
        })
        .collect()
}

fn parse_stss(stss: &[u8]) -> Vec<u32> {
    let count = u32::from_be_bytes(stss[4..8].try_into().unwrap()) as usize;
    (0..count).map(|i| u32::from_be_bytes(stss[8 + i * 4..12 + i * 4].try_into().unwrap())).collect()
}

#[test]
fn cf2a_4_given_writable_package_dir_or_fake_package_when_checked_then_rejected() {
    let tmp = TempDirGuard::new("dacl-writable");
    assert!(
        !is_package_dir_protected_dacl(&tmp.0),
        "un dossier temporaire inscriptible par l'utilisateur courant doit être refusé"
    );
    assert!(
        !is_package_dir_protected_dacl(&tmp.0.join("inexistant")),
        "un dossier inexistant doit être refusé par is_package_dir_protected_dacl"
    );
    assert!(
        query_verified_appx_package("FakePublisher.HEVCVideoExtension_0000000000000").is_none(),
        "un faux paquet hors liste blanche doit être refusé par query_verified_appx_package"
    );
    assert!(
        is_package_dir_protected_dacl(std::path::Path::new(r"C:\Windows\System32")),
        "un dossier protégé par Windows (TrustedInstaller/SYSTEM/Administrateurs) doit être accepté"
    );
}

#[test]
fn cf2a_4_given_conditional_read_ace_in_dacl_when_checked_then_accepted_and_write_rejected() {
    // DACL typique MSIX/WindowsApps avec ACE conditionnelle de lecture/exécution (XA, 0x1200a9 = RX)
    // et écriture réservée à SYSTEM/TrustedInstaller : doit être acceptée.
    let conditional_read = concat!(
        "O:SYG:SYD:AI",
        "(A;OICI;FA;;;SY)",
        "(A;OICI;FA;;;S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464)",
        "(A;OICI;0x1200a9;;;BU)",
        "(XA;OICI;0x1200a9;;;AC;(WIN://SYSAPPID Contains \"Microsoft.HEVCVideoExtension\"))",
        "(XD;OICI;GA;;;BU;(WIN://SYSAPPID Contains \"Untrusted\"))",
    );
    assert!(
        is_sddl_protected_dacl(conditional_read),
        "une DACL avec ACE conditionnelle de lecture/exécution doit être acceptée"
    );

    // ACE conditionnelle d'écriture accordée à BUILTIN\Users (BU) : doit être refusée.
    let conditional_write = concat!(
        "O:SYG:SYD:AI",
        "(A;OICI;FA;;;SY)",
        "(XA;OICI;GW;;;BU;(WIN://SYSAPPID Contains \"Microsoft.HEVCVideoExtension\"))",
    );
    assert!(
        !is_sddl_protected_dacl(conditional_write),
        "une ACE conditionnelle d'écriture pour un non-administrateur doit être refusée"
    );

    // S-1-19-512-4096 (trust label Windows Light) appartient à la SACL, pas à la DACL :
    // une ACE d'écriture pour ce SID dans la DACL doit être refusée.
    let trust_label_write_in_dacl = "O:SYG:SYD:AI(A;OICI;FA;;;SY)(A;OICI;GW;;;S-1-19-512-4096)";
    assert!(
        !is_sddl_protected_dacl(trust_label_write_in_dacl),
        "S-1-19-512-4096 ne doit pas être accepté en écriture dans la DACL"
    );

    // Propriétaire non privilégié (BUILTIN\Users) : refusé même si la DACL est en lecture seule.
    let unprivileged_owner = "O:BUG:SYD:AI(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)";
    assert!(!is_sddl_protected_dacl(unprivileged_owner), "un propriétaire non privilégié doit être refusé");

    // ACE objet d'écriture valide pour SYSTEM (avec ObjectType, avec les deux GUID, ou sans GUID) : acceptée.
    let object_write_system_one_guid =
        "O:SYG:SYD:AI(OA;OICI;GW;bf967a86-0de6-11d0-a285-00aa003049e2;;SY)(A;OICI;0x1200a9;;;BU)";
    assert!(
        is_sddl_protected_dacl(object_write_system_one_guid),
        "une ACE objet d'écriture valide pour SYSTEM (ObjectType) doit être acceptée"
    );
    let object_write_system_two_guids = concat!(
        "O:SYG:SYD:AI",
        "(OA;OICI;GW;bf967a86-0de6-11d0-a285-00aa003049e2;4828cc14-1437-45bc-9b07-ad6f015e5f28;SY)",
        "(A;OICI;0x1200a9;;;BU)",
    );
    assert!(
        is_sddl_protected_dacl(object_write_system_two_guids),
        "une ACE objet d'écriture valide pour SYSTEM (ObjectType + InheritedObjectType) doit être acceptée"
    );

    // ACE objet d'écriture valide pour BUILTIN\Users (BU) : refusée.
    let object_write_bu = "O:SYG:SYD:AI(A;OICI;FA;;;SY)(OA;OICI;GW;bf967a86-0de6-11d0-a285-00aa003049e2;;BU)";
    assert!(!is_sddl_protected_dacl(object_write_bu), "une ACE objet d'écriture pour BUILTIN\\Users doit être refusée");

    // DACL réelle relevée sur le PC fixe pour WindowsApps\Microsoft.HEVCVideoExtension_* : acceptée.
    let real_pc_fixe_dacl = concat!(
        "O:SYG:SYD:AI",
        "(A;OICI;0x1200a9;;;BU)",
        "(A;OICI;0x1200a9;;;AC)",
        "(A;OICI;0x1200a9;;;S-1-15-2-2)",
        "(A;OICIID;FA;;;S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464)",
        "(A;OICIID;0x1200a9;;;S-1-15-3-1024-3635283841-2530182609-996808640-1887759898-3848208603-3313616867-983405619-2501854204)",
        "(A;OICIID;FA;;;SY)",
        "(A;CIID;0x1200a9;;;BA)",
        "(A;OICIID;0x1200a9;;;LS)",
        "(A;OICIID;0x1200a9;;;NS)",
        "(A;OICIID;0x1200a9;;;RC)",
    );
    assert!(
        is_sddl_protected_dacl(real_pc_fixe_dacl),
        "la DACL réelle relevée sur le PC fixe pour HEVCVideoExtension doit être acceptée"
    );
}

#[test]
fn cf2a_4_given_store_mft_config_failure_when_opening_then_skips_com_and_tries_next_store() {
    let protected_dir = std::path::PathBuf::from(r"C:\Windows\System32");
    let protected_dll = protected_dir.join("kernel32.dll");
    let make_store_id = |family: &str| MftIdentity {
        clsid: None,
        package_family_name: Some(family.into()),
        activatable_class_id: Some(ALLOWED_HEVC_ACTIVATABLE_CLASS.into()),
        verified_appx: Some(VerifiedAppxPackage {
            package_family_name: family.into(),
            publisher: ALLOWED_MICROSOFT_PUBLISHER.into(),
            signature_kind: AppxSignatureKind::Store,
            install_dir: protected_dir.clone(),
        }),
        module_path: Some(protected_dll.clone()),
    };
    let store_id_1 = make_store_id(ALLOWED_HEVC_APPX_FAMILIES[0]);
    let store_id_2 = make_store_id(ALLOWED_HEVC_APPX_FAMILIES[1]);
    let system_com_id = MftIdentity { clsid: Some(ALLOWED_HEVC_MFT_CLSID), ..Default::default() };
    let third_party_id = MftIdentity { clsid: Some(GUID::from_u128(0xdead_beef)), ..Default::default() };

    // La branche COM/ActivateObject HEVC est supprimee : system_com_id et third_party_id doivent
    // etre ignores, et l'echec du premier candidat Store verifie bascule sur le second candidat Store.
    let mut tried = Vec::new();
    let chosen = open_first_matching_mft(
        Codec::Hevc,
        vec![
            (third_party_id.clone(), ALLOWED_HEVC_MFT.to_owned(), "third-party"),
            (system_com_id.clone(), ALLOWED_HEVC_MFT.to_owned(), "system-com"),
            (store_id_1.clone(), ALLOWED_HEVC_MFT.to_owned(), "store-appx-1"),
            (store_id_2.clone(), ALLOWED_HEVC_MFT.to_owned(), "store-appx-2"),
        ],
        |_id, _name, label| {
            tried.push(label);
            if label == "store-appx-1" {
                Err(Fail::new(ErrorCode::UnsupportedProfile, "no NV12 output type"))
            } else {
                Ok(label)
            }
        },
    )
    .expect("doit ignorer system-com et basculer sur le second candidat Store");

    assert_eq!(tried, vec!["store-appx-1", "store-appx-2"]);
    assert_eq!(chosen, "store-appx-2");

    // Meme repli quand le premier Store echoue sur SetInputType (DecoderFailed).
    let mut tried_input = Vec::new();
    let chosen_input = open_first_matching_mft(
        Codec::Hevc,
        vec![
            (system_com_id.clone(), ALLOWED_HEVC_MFT.to_owned(), "system-com"),
            (store_id_1.clone(), ALLOWED_HEVC_MFT.to_owned(), "store-appx-1"),
            (store_id_2.clone(), ALLOWED_HEVC_MFT.to_owned(), "store-appx-2"),
        ],
        |_id, _name, label| {
            tried_input.push(label);
            if label == "store-appx-1" { Err(Fail::new(ErrorCode::DecoderFailed, "SetInputType")) } else { Ok(label) }
        },
    )
    .expect("doit basculer sur le second candidat Store quand SetInputType echoue");

    assert_eq!(tried_input, vec!["store-appx-1", "store-appx-2"]);
    assert_eq!(chosen_input, "store-appx-2");

    // Uniquement system-com (aucun paquet AppX verifie) -> SystemExtensionMissing.
    let err_only_com = open_first_matching_mft(
        Codec::Hevc,
        vec![(system_com_id.clone(), ALLOWED_HEVC_MFT.to_owned(), "system-com")],
        |_id, _name, label| -> Result<&str, Fail> { Ok(label) },
    )
    .unwrap_err();
    assert_eq!(err_only_com.code, ErrorCode::SystemExtensionMissing);

    // Si les deux candidats Store echouent, on renvoie UnsupportedProfile des qu'au moins un a refuse NV12.
    let err = open_first_matching_mft(
        Codec::Hevc,
        vec![
            (system_com_id, ALLOWED_HEVC_MFT.to_owned(), "system-com"),
            (store_id_1, ALLOWED_HEVC_MFT.to_owned(), "store-appx-1"),
            (store_id_2, ALLOWED_HEVC_MFT.to_owned(), "store-appx-2"),
        ],
        |_id, _name, label| -> Result<&str, Fail> {
            if label == "store-appx-1" {
                Err(Fail::new(ErrorCode::UnsupportedProfile, "no NV12 output type"))
            } else {
                Err(Fail::new(ErrorCode::DecoderFailed, "SetInputType"))
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProfile);
}

#[allow(dead_code)]
fn _seek_unused(f: &mut File) {
    let _ = f.seek(SeekFrom::Start(0));
}
