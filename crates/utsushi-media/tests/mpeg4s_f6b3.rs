//! Tests TDD du lot F.6b.3 : decodeur MPEG-4 Part 2 via `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`),
//! liste blanche stricte (CF6b-6), rejet dimensions excessives avant allocation (CF6b-3),
//! DLL absente -> erreur typee (CF6b-4), validation taille/stride copie CPU->D3D11,
//! decodage complet + reprise apres FLUSH, >= 10 seeks sans fuite de poignees, flux corrompu sans panique.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use utsushi_ipc::limits::MAX_DIMENSION;
use utsushi_ipc::packet::{
    PacketMessage, PacketSession, StreamInit, VideoPacket, read_packet_message, write_packet_message,
};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Message, Peer, PixelFormat, Role, Rotation, Sar};
use utsushi_media::Runtime;
use utsushi_media::annexb::{CodecConfig, packet_to_annexb};
use utsushi_media::gpu::{Gpu, validate_nv12_upload_layout};
use utsushi_media::mft::MftDecoder;
use utsushi_media::mft_mpeg4s::{
    ALLOWED_MPEG4S_MFT_CLSID, ALLOWED_MPEG4S_MFT_DLL, ALLOWED_MPEG4S_MFT_NAME, MAX_MPEG4S_OUTPUT_BUFFER_BYTES,
    MAX_MPEG4S_OUTPUT_TYPES, Mpeg4sMft, has_split_mpeg4_header, is_allowed_mpeg4s_mft, is_allowed_system_mpeg4s_dll,
    validate_lock2d_bounds, validate_mpeg4s_dimensions, validate_negotiated_nv12_params, validate_output_buffer_size,
};
mod commun;

use utsushi_media::packet_decoder::PacketDecoder;
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Policies, Supervisor, Timeouts, create_duplex_pipe,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{MFVideoFormat_NV12, MFVideoFormat_YV12};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
use windows::core::GUID;

fn default_adapter_luid() -> u64 {
    #[allow(unsafe_code)]
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().expect("CreateDXGIFactory1");
        let adapter = factory.EnumAdapters1(0).expect("EnumAdapters1(0)");
        let desc = adapter.GetDesc1().expect("GetDesc1");
        ((desc.AdapterLuid.HighPart as u32 as u64) << 32) | (desc.AdapterLuid.LowPart as u64)
    }
}

fn process_handle_count() -> u32 {
    let mut count = 0u32;
    #[allow(unsafe_code)]
    unsafe {
        let _ = GetProcessHandleCount(GetCurrentProcess(), &mut count);
    }
    count
}

struct AviPacket {
    data: Vec<u8>,
    is_keyframe: bool,
    index: usize,
}

fn parse_synth_avi_video_packets(avi: &[u8]) -> Vec<AviPacket> {
    assert!(avi.len() >= 12 && &avi[0..4] == b"RIFF" && &avi[8..12] == b"AVI ");
    let mut movi_range = None;
    let mut idx1_slice: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= avi.len() {
        let fourcc = &avi[pos..pos + 4];
        let size = u32::from_le_bytes(avi[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let dstart = pos + 8;
        let dend = dstart.saturating_add(size).min(avi.len());
        if fourcc == b"LIST" && dstart + 4 <= dend && &avi[dstart..dstart + 4] == b"movi" {
            movi_range = Some((dstart + 4, dend));
        } else if fourcc == b"idx1" {
            idx1_slice = Some(&avi[dstart..dend]);
        }
        pos = dstart.saturating_add(size + (size & 1));
    }
    let (mstart, mend) = movi_range.expect("LIST movi");
    let mut kf_flags = Vec::new();
    if let Some(idx) = idx1_slice {
        for entry in idx.as_chunks::<16>().0 {
            if &entry[0..4] == b"00dc" || &entry[0..4] == b"00db" {
                let flags = u32::from_le_bytes(entry[4..8].try_into().unwrap());
                kf_flags.push((flags & 0x10) != 0);
            }
        }
    }
    let mut packets = Vec::new();
    let mut cpos = mstart;
    let mut vid_idx = 0usize;
    while cpos + 8 <= mend {
        let id = &avi[cpos..cpos + 4];
        let size = u32::from_le_bytes(avi[cpos + 4..cpos + 8].try_into().unwrap()) as usize;
        let dstart = cpos + 8;
        let dend = dstart.saturating_add(size).min(mend);
        if (id == b"00dc" || id == b"00db") && dend > dstart {
            let is_kf = kf_flags.get(vid_idx).copied().unwrap_or(vid_idx == 0);
            packets.push(AviPacket { data: avi[dstart..dend].to_vec(), is_keyframe: is_kf, index: vid_idx });
            vid_idx += 1;
        } else if id == b"00dc" || id == b"00db" {
            vid_idx += 1;
        }
        cpos = dstart.saturating_add(size + (size & 1));
    }
    packets
}

/// Genere un AVI Xvid ASP L5 synthetique (`ZZ-TEST-*`) avec B-frames et packed bitstream via `ffmpeg`.
fn generate_synth_xvid_avi() -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("utsushi-f6b3-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("ZZ-TEST-xvid-packed.avi");
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=512x272:rate=30000/1001:duration=3",
            "-c:v",
            "libxvid",
            "-vtag",
            "XVID",
            "-bf",
            "2",
            "-g",
            "30",
            "-b:v",
            "600k",
            "-an",
        ])
        .arg(&path)
        .status()
        .ok()?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let bytes = std::fs::read(&path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

// ---- CF6b-3 : dimensions excessives ou invalides refusees avant toute allocation ----

#[test]
fn given_excessive_or_invalid_dimensions_when_validated_then_rejected_before_allocation() {
    assert_eq!(validate_mpeg4s_dimensions(512, 272), Ok(()));
    assert_eq!(validate_mpeg4s_dimensions(MAX_DIMENSION, MAX_DIMENSION), Ok(()));

    assert_eq!(validate_mpeg4s_dimensions(0, 272).unwrap_err().code, ErrorCode::CorruptMedia);
    assert_eq!(validate_mpeg4s_dimensions(512, 0).unwrap_err().code, ErrorCode::CorruptMedia);
    assert_eq!(validate_mpeg4s_dimensions(513, 272).unwrap_err().code, ErrorCode::CorruptMedia);
    assert_eq!(validate_mpeg4s_dimensions(512, 273).unwrap_err().code, ErrorCode::CorruptMedia);
    assert_eq!(validate_mpeg4s_dimensions(MAX_DIMENSION + 2, 272).unwrap_err().code, ErrorCode::LimitExceeded);
    assert_eq!(validate_mpeg4s_dimensions(512, MAX_DIMENSION + 2).unwrap_err().code, ErrorCode::LimitExceeded);
    assert_eq!(validate_mpeg4s_dimensions(u32::MAX, u32::MAX).unwrap_err().code, ErrorCode::LimitExceeded);
}

#[test]
fn given_invalid_nv12_upload_layout_when_checked_then_refused_before_copy() {
    // 512x272 NV12 contigu : 512 * (272 + 136) = 208 896 octets.
    assert_eq!(validate_nv12_upload_layout(512, 272, 512, 208_896), Ok(208_896));
    // Stride plus large que la largeur : 640 * 408 = 261 120 octets.
    assert_eq!(validate_nv12_upload_layout(512, 272, 640, 261_120), Ok(261_120));

    // Stride inferieur a la largeur -> refuse.
    assert_eq!(validate_nv12_upload_layout(512, 272, 510, 300_000).unwrap_err().code, ErrorCode::DecoderFailed);
    // Tampon trop petit d'un octet -> refuse.
    assert_eq!(validate_nv12_upload_layout(512, 272, 512, 208_895).unwrap_err().code, ErrorCode::DecoderFailed);
    // Dimensions excessives -> LimitExceeded.
    assert_eq!(
        validate_nv12_upload_layout(MAX_DIMENSION + 2, 272, MAX_DIMENSION + 2, usize::MAX).unwrap_err().code,
        ErrorCode::LimitExceeded
    );
    // Dimensions impaires ou nulles -> CorruptMedia.
    assert_eq!(validate_nv12_upload_layout(0, 272, 512, 208_896).unwrap_err().code, ErrorCode::CorruptMedia);
    assert_eq!(validate_nv12_upload_layout(511, 272, 512, 208_896).unwrap_err().code, ErrorCode::CorruptMedia);
}

// ---- CF6b-4 : DLL absente -> erreur typee ----

#[test]
fn given_missing_mpeg4s_dll_when_loaded_then_typed_decoder_failed_error() {
    let _rt = Runtime::start().expect("MF runtime");
    let err = match Mpeg4sMft::open_with_dll_name(512, 272, "zz_test_missing_mp4sdecd.dll") {
        Ok(_) => panic!("ouverture DLL absente aurait du echouer"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::DecoderFailed);
}

// ---- Points 3 et 4 : plafond cbSize, renegociation NV12 et bornes Lock2DSize ----

#[test]
fn given_nv12_renegotiation_and_cbsize_and_lock2d_bounds_when_invalid_then_refused_with_exact_error() {
    // 1. Plafond cbSize avant allocation (512x272 NV12 = 208 896 o, cap = 4x = 835 584 o).
    assert_eq!(validate_output_buffer_size(512, 272, 512, 208_896), Ok(208_896));
    assert_eq!(validate_output_buffer_size(512, 272, 512, 0), Ok(208_896));
    assert_eq!(validate_output_buffer_size(512, 272, 512, 900_000).unwrap_err().code, ErrorCode::LimitExceeded);
    assert_eq!(
        validate_output_buffer_size(512, 272, 512, MAX_MPEG4S_OUTPUT_BUFFER_BYTES + 1).unwrap_err().code,
        ErrorCode::LimitExceeded
    );

    // 2. Renegociation NV12 : sous-type, dimensions, pas de ligne.
    assert_eq!(validate_negotiated_nv12_params(MFVideoFormat_NV12, 512, 272, 512, 272, Some(512)), Ok(Some(512)));
    assert_eq!(validate_negotiated_nv12_params(MFVideoFormat_NV12, 512, 272, 512, 272, None), Ok(None));
    assert_eq!(
        validate_negotiated_nv12_params(MFVideoFormat_YV12, 512, 272, 512, 272, Some(512)).unwrap_err().code,
        ErrorCode::UnsupportedProfile
    );
    assert_eq!(
        validate_negotiated_nv12_params(MFVideoFormat_NV12, 512, 272, 640, 360, Some(640)).unwrap_err().code,
        ErrorCode::UnsupportedProfile
    );
    assert_eq!(
        validate_negotiated_nv12_params(MFVideoFormat_NV12, 512, 272, 512, 272, Some(-512)).unwrap_err().code,
        ErrorCode::DecoderFailed
    );
    assert_eq!(
        validate_negotiated_nv12_params(MFVideoFormat_NV12, 512, 272, 512, 272, Some(256)).unwrap_err().code,
        ErrorCode::DecoderFailed
    );

    // 3. Bornes IMF2DBuffer2::Lock2DSize : debut/longueur reels, pas negatif ou trop court, debordement.
    assert_eq!(validate_lock2d_bounds(512, 272, 0x1000, 208_896, 0x1000, 512), Ok(208_896));
    assert_eq!(validate_lock2d_bounds(512, 272, 0x1000, 208_896 + 64, 0x1040, 512), Ok(208_896));
    // Pas negatif ou nul -> refuse.
    assert_eq!(
        validate_lock2d_bounds(512, 272, 0x1000, 300_000, 0x1000, -512).unwrap_err().code,
        ErrorCode::DecoderFailed
    );
    assert_eq!(
        validate_lock2d_bounds(512, 272, 0x1000, 300_000, 0x1000, 0).unwrap_err().code,
        ErrorCode::DecoderFailed
    );
    // scanline0 avant buf_start -> refuse.
    assert_eq!(
        validate_lock2d_bounds(512, 272, 0x2000, 300_000, 0x1000, 512).unwrap_err().code,
        ErrorCode::DecoderFailed
    );
    // Longueur accessible apres offset trop courte d'un octet -> refuse.
    assert_eq!(
        validate_lock2d_bounds(512, 272, 0x1000, 208_896 + 63, 0x1040, 512).unwrap_err().code,
        ErrorCode::DecoderFailed
    );
}

// ---- CF6b-6 : liste blanche stricte System32\mp4sdecd.dll + CLSID exact ----

#[test]
fn given_mpeg4s_whitelist_when_checked_then_only_exact_system32_dll_and_clsid_accepted() {
    assert!(is_allowed_mpeg4s_mft(Some(ALLOWED_MPEG4S_MFT_CLSID), Some(ALLOWED_MPEG4S_MFT_NAME)));
    assert!(!is_allowed_mpeg4s_mft(Some(GUID::zeroed()), Some(ALLOWED_MPEG4S_MFT_NAME)));
    assert!(!is_allowed_mpeg4s_mft(Some(ALLOWED_MPEG4S_MFT_CLSID), Some("ThirdParty Xvid MFT")));
    assert!(!is_allowed_mpeg4s_mft(None, Some(ALLOWED_MPEG4S_MFT_NAME)));

    // Chemins hors System32, relatifs, UNC ou mauvaise DLL : tous refuses.
    assert!(!is_allowed_system_mpeg4s_dll(Path::new(ALLOWED_MPEG4S_MFT_DLL)));
    assert!(!is_allowed_system_mpeg4s_dll(Path::new(r"C:\Temp\mp4sdecd.dll")));
    assert!(!is_allowed_system_mpeg4s_dll(Path::new(r"\\server\share\mp4sdecd.dll")));
    assert!(!is_allowed_system_mpeg4s_dll(Path::new(r"C:\Windows\System32\..\Temp\mp4sdecd.dll")));
    assert!(!is_allowed_system_mpeg4s_dll(Path::new(r"C:\Windows\System32\MSAudDecMFT.dll")));

    let sys32_dll = Path::new(r"C:\Windows\System32").join(ALLOWED_MPEG4S_MFT_DLL);
    if sys32_dll.is_file() {
        assert!(is_allowed_system_mpeg4s_dll(&sys32_dll));
    }
}

// ---- Decodage complet, FLUSH, >= 10 seeks sans fuite de poignees, flux corrompu ----

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_synth_xvid_packed_stream_when_decoded_and_flushed_10_times_then_complete_monotonic_and_no_handle_leak() {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if commun::run_isolated_if_parent(
        &ALONE,
        "given_synth_xvid_packed_stream_when_decoded_and_flushed_10_times_then_complete_monotonic_and_no_handle_leak",
    ) {
        return;
    }
    let Some(avi) = generate_synth_xvid_avi() else {
        eprintln!("ffmpeg/libxvid absent : test GPU MPEG-4 Part 2 ignore");
        return;
    };
    let packets = parse_synth_avi_video_packets(&avi);
    assert!(packets.len() >= 80, "trop peu de paquets AVI : {}", packets.len());
    let kf_positions: Vec<usize> =
        packets.iter().enumerate().filter(|(_, p)| p.is_keyframe).map(|(pos, _)| pos).collect();
    assert!(kf_positions.len() >= 2, "au moins 2 keyframes requises");

    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_adapter_luid()).expect("Gpu::new");
    let mut decoder = PacketDecoder::new(&gpu);

    // 1. Handshake + StreamInit Mpeg4Part2.
    decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
    let init = StreamInit {
        epoch: 1,
        codec: Codec::Mpeg4Part2,
        width: 512,
        height: 272,
        matrix: ColorMatrix::Bt601,
        full_range: false,
        sar: Sar::new(1, 1),
        rotation: Rotation::Deg0,
        codec_private: packets[0].data[..packets[0].data.len().min(64)].to_vec(),
    };
    decoder.handle_message(&PacketMessage::StreamInit(init.clone())).expect("StreamInit");

    // 2. Decodage complet (N-VOPs conserves tels quels) + drain.
    let frame_dur_us: i64 = 33_367;
    let mut full_frames = Vec::new();
    for pkt in &packets {
        let frames = decoder
            .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                epoch: 1,
                pts_us: (pkt.index as i64) * frame_dur_us,
                dts_us: None,
                is_keyframe: pkt.is_keyframe,
                discontinuity: false,
                data: pkt.data.clone(),
            }))
            .expect("VideoPacket");
        full_frames.extend(frames);
    }
    full_frames.extend(decoder.handle_message(&PacketMessage::Eos { epoch: 1 }).expect("Eos"));
    assert_eq!(full_frames.len(), 88, "toutes les images doivent etre sorties sans perte");
    for w in full_frames.windows(2) {
        assert!(w[1].pts_us > w[0].pts_us, "PTS strictement croissants : {} <= {}", w[1].pts_us, w[0].pts_us);
    }

    // 3. Reprise apres FLUSH a la 2e keyframe + 10 cycles de seek sans fuite de poignees.
    let seek_kf = kf_positions[1];
    let expected_seek_frames = packets.len() - seek_kf;

    // Un premier cycle d'echauffement avant la mesure de poignees.
    let mut epoch = 2u32;
    let run_seek_cycle = |dec: &mut PacketDecoder<'_>, ep: u32| -> usize {
        let mut s_init = init.clone();
        s_init.epoch = ep;
        dec.handle_message(&PacketMessage::StreamInit(s_init)).expect("StreamInit seek");
        let mut out = Vec::new();
        for (i, pkt) in packets[seek_kf..].iter().enumerate() {
            let f = dec
                .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                    epoch: ep,
                    pts_us: (pkt.index as i64) * frame_dur_us,
                    dts_us: None,
                    is_keyframe: pkt.is_keyframe,
                    discontinuity: i == 0,
                    data: pkt.data.clone(),
                }))
                .expect("VideoPacket seek");
            out.extend(f);
        }
        out.extend(dec.handle_message(&PacketMessage::Eos { epoch: ep }).expect("Eos seek"));
        for w in out.windows(2) {
            assert!(w[1].pts_us > w[0].pts_us, "PTS non monotones apres seek");
        }
        out.len()
    };

    let warm = run_seek_cycle(&mut decoder, epoch);
    assert_eq!(warm, expected_seek_frames, "reprise apres FLUSH sans image perdue");

    let handles_before = process_handle_count();
    for _ in 0..10 {
        epoch += 1;
        let count = run_seek_cycle(&mut decoder, epoch);
        assert_eq!(count, expected_seek_frames);
    }
    let handles_after = process_handle_count();
    let delta = handles_after as i64 - handles_before as i64;
    assert!(
        delta <= 0,
        "fuite de poignees detectee sur 10 seeks MPEG-4 Part 2 : before={handles_before}, after={handles_after}, delta={delta}"
    );
}

#[test]
fn given_corrupt_mpeg4_packets_when_decoded_then_exact_typed_errors_and_no_panic() {
    let _rt = Runtime::start().expect("MF runtime");
    let mut mft = Mpeg4sMft::open(512, 272).expect("Mpeg4sMft::open");

    // 0. Sans VOL de reference pose (Point 1) : refuse avant ProcessInput (compteur == 0).
    let err_no_ref = mft.try_push_input(&[0x00, 0x00, 0x01, 0xB6, 0x00], 0).unwrap_err();
    assert_eq!(err_no_ref.code, ErrorCode::CorruptMedia);
    assert_eq!(err_no_ref.at, "mpeg4 reference vol missing");
    assert_eq!(mft.process_input_calls(), 0);

    // Pose du VOL de reference valide avant les tests de paquets corrompus.
    let valid_vol = utsushi_ipc::mpeg4::find_and_parse_vol(&synth_vol(512, 272, 1, 8, false, false, false))
        .expect("VOL de reference valide");
    mft.set_reference_vol(&valid_vol).expect("set_reference_vol");

    // 1. Paquet vide -> CorruptMedia AVANT ProcessInput (compteur reste a 0).
    let err_empty = mft.try_push_input(&[], 0).unwrap_err();
    assert_eq!(err_empty.code, ErrorCode::CorruptMedia);
    assert_eq!(err_empty.at, "empty mpeg4 packet");
    assert_eq!(mft.process_input_calls(), 0);

    // 2. VOL tronque et VOL malforme dans un paquet -> CorruptMedia AVANT ProcessInput (compteur reste a 0).
    let err_trunc = mft.try_push_input(&[0x00, 0x00, 0x01, 0x20, 0x00], 33_367).unwrap_err();
    assert_eq!(err_trunc.code, ErrorCode::CorruptMedia);
    assert_eq!(err_trunc.at, "mpeg4 vol truncated");
    assert_eq!(mft.process_input_calls(), 0);

    let err_malformed = mft.try_push_input(&[0x00, 0x00, 0x01, 0x20, 0x00, 0x84, 0x00, 0x00], 33_367).unwrap_err();
    assert_eq!(err_malformed.code, ErrorCode::CorruptMedia);
    assert_eq!(err_malformed.at, "mpeg4 vol malformed");
    assert_eq!(mft.process_input_calls(), 0);

    // 3. VOL QPel et GMC injectes directement dans Mpeg4sMft -> UnsupportedProfile AVANT ProcessInput.
    let err_qpel = mft.try_push_input(&synth_vol(512, 272, 1, 8, false, false, true), 66_734).unwrap_err();
    assert_eq!(err_qpel.code, ErrorCode::UnsupportedProfile);
    assert_eq!(err_qpel.at, "mpeg4 vol changed");
    assert_eq!(mft.process_input_calls(), 0);

    let err_gmc = mft.try_push_input(&synth_vol(512, 272, 1, 8, false, true, false), 100_101).unwrap_err();
    assert_eq!(err_gmc.code, ErrorCode::UnsupportedProfile);
    assert_eq!(err_gmc.at, "mpeg4 vol changed");
    assert_eq!(mft.process_input_calls(), 0);

    // 4. Bruit pur sans VOL (ne panique pas et ne produit aucune image fantome, ou renvoie une erreur typee).
    for (i, payload) in [&[0x00, 0x00, 0x01, 0xB6][..], &[0xFF; 17][..], &[0x00; 7][..]].iter().enumerate() {
        match mft.try_push_input(payload, (i as i64) * 33_367) {
            Ok(_) => match mft.pull_one_output() {
                Ok(frame) => assert!(frame.is_none(), "du bruit pur ne doit produire aucune image"),
                Err(e) => assert!(
                    matches!(e.code, ErrorCode::DecoderFailed | ErrorCode::CorruptMedia),
                    "erreur inattendue en sortie sur bruit pur : {e:?}"
                ),
            },
            Err(e) => assert!(
                matches!(e.code, ErrorCode::DecoderFailed | ErrorCode::CorruptMedia),
                "erreur inattendue sur bruit pur : {e:?}"
            ),
        }
    }
    if let Err(e) = mft.begin_drain() {
        assert!(
            matches!(e.code, ErrorCode::DecoderFailed | ErrorCode::CorruptMedia),
            "erreur inattendue au begin_drain : {e:?}"
        );
    } else {
        match mft.pull_one_output() {
            Ok(frame) => assert!(frame.is_none(), "drain apres bruit pur ne doit produire aucune image"),
            Err(e) => assert!(
                matches!(e.code, ErrorCode::DecoderFailed | ErrorCode::CorruptMedia),
                "erreur inattendue au drain : {e:?}"
            ),
        }
    }
}

#[test]
fn given_excessive_dimensions_when_opening_mpeg4s_mft_then_limit_exceeded_before_allocation() {
    let _rt = Runtime::start().expect("MF runtime");
    let err_w = match Mpeg4sMft::open(MAX_DIMENSION + 2, 272) {
        Ok(_) => panic!("ouverture largeur excessive aurait du echouer"),
        Err(e) => e,
    };
    assert_eq!(err_w.code, ErrorCode::LimitExceeded);

    let err_h = match Mpeg4sMft::open(512, MAX_DIMENSION + 2) {
        Ok(_) => panic!("ouverture hauteur excessive aurait du echouer"),
        Err(e) => e,
    };
    assert_eq!(err_h.code, ErrorCode::LimitExceeded);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_excessive_dimensions_when_opening_mft_decoder_mpeg4_then_limit_exceeded_before_gpu_pool() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_adapter_luid()).expect("Gpu::new");
    let err = match MftDecoder::open(&gpu, Codec::Mpeg4Part2, MAX_DIMENSION + 2, 272) {
        Ok(_) => panic!("ouverture aurait du echouer"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::LimitExceeded);
}

// ---- CF6b-6 : vrai processus utsushi-decode confine sous AppContainer utsushi.decode ----

struct StagedExe {
    dir: PathBuf,
    exe: PathBuf,
}

impl StagedExe {
    fn stage() -> Self {
        let src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-decode"));
        let dir = std::env::temp_dir().join(format!("utsushi-f6b3-ac-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create staging dir");
        let exe = dir.join("utsushi-decode.exe");
        std::fs::copy(&src, &exe).expect("copy utsushi-decode.exe");
        let _ = Command::new("icacls").arg(&dir).args(["/grant", "*S-1-15-2-1:(OI)(CI)(RX)"]).output();
        Self { dir, exe }
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_confined_utsushi_decode_appcontainer_when_decoding_mpeg4_part2_then_pool_init_and_frames_delivered() {
    let Some(avi) = generate_synth_xvid_avi() else {
        eprintln!("ffmpeg/libxvid absent : test AppContainer MPEG-4 Part 2 ignore");
        return;
    };
    let packets = parse_synth_avi_video_packets(&avi);
    let staged = StagedExe::stage();
    let luid = default_adapter_luid();

    let sup = Supervisor::new().expect("Supervisor");
    let (producer_end, decode_end) = create_duplex_pipe().expect("create_duplex_pipe");
    let (mut pipe_reader, mut pipe_writer) = producer_end.split().expect("split duplex pipe");

    let mut child = sup
        .spawn(
            &ChildSpec {
                exe: staged.exe.clone(),
                args: vec!["--luid".into(), format!("{luid:x}"), "--packet-ipc".into()],
                work_dir: None,
                confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
                policies: Policies::STRICT,
            },
            Peer::Decode,
            Timeouts::default(),
        )
        .expect("spawn confined utsushi-decode");

    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000);
    assert!(child.matches_profile(&AppContainerProfile::DECODE).expect("matches_profile"));

    let wait_msg = |ch: &mut utsushi_process::Child, ctx: &str| -> Message {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            assert!(!rem.is_zero(), "delai depasse en attente d'un message de utsushi-decode ({ctx})");
            if let Some(ev) = ch.next_event(rem) {
                match ev {
                    Event::Message(m) => return m,
                    Event::Failed(f) => panic!("fils arrete de facon inattendue ({ctx}) : {f:?}"),
                }
            }
        }
    };

    assert_eq!(wait_msg(&mut child, "Hello"), Message::Hello { role: Role::Decode });
    child.open_pipe_duplex(&decode_end, 1, 0).expect("open_pipe_duplex");
    drop(decode_end);

    let vol_header = packets[0].data[..packets[0].data.len().min(64)].to_vec();
    let writer_thread = std::thread::spawn(move || {
        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).expect("Hello v2");
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Mpeg4Part2,
                width: 512,
                height: 272,
                matrix: ColorMatrix::Bt601,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: vol_header,
            }),
        )
        .expect("StreamInit");
        let mut in_flight: usize = 1;
        let frame_dur_us: i64 = 33_367;
        for (idx, pkt) in packets.iter().enumerate() {
            while in_flight >= 32 {
                match read_packet_message(&mut pipe_reader).expect("read back pipe") {
                    Some(PacketMessage::Credit { packets: n, .. }) => {
                        in_flight = in_flight.saturating_sub(n as usize);
                    }
                    Some(PacketMessage::Hello { .. }) => {}
                    other => panic!("message retour inattendu : {other:?}"),
                }
            }
            if let Err(e) = write_packet_message(
                &mut pipe_writer,
                &PacketMessage::VideoPacket(VideoPacket {
                    epoch: 1,
                    pts_us: (pkt.index as i64) * frame_dur_us,
                    dts_us: None,
                    is_keyframe: pkt.is_keyframe,
                    discontinuity: false,
                    data: pkt.data.clone(),
                }),
            ) {
                eprintln!("writer_thread stopped at pkt {idx}: {e:?}");
                return;
            }
            in_flight += 1;
        }
        let _ = write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 1 });
    });

    let pool = match wait_msg(&mut child, "PoolInit") {
        Message::PoolInit(p) => p,
        other => panic!("PoolInit attendu, recu {other:?}"),
    };
    assert_eq!(pool.width, 512);
    assert_eq!(pool.height, 272);
    assert_eq!(pool.pixel_format, PixelFormat::Nv12);
    assert_eq!(pool.decoder, ALLOWED_MPEG4S_MFT_NAME);

    let mut frame_count = 0usize;
    let mut last_pts: Option<i64> = None;
    loop {
        match wait_msg(&mut child, "FrameReady") {
            Message::FrameReady { epoch, slot, fence_val, pts_us } => {
                assert_eq!(epoch, 1);
                if let Some(prev) = last_pts {
                    assert!(pts_us > prev, "PTS non monotones en AppContainer : {pts_us} <= {prev}");
                }
                last_pts = Some(pts_us);
                frame_count += 1;
                child.send(Message::FrameRelease { epoch, slot, fence_val }).expect("FrameRelease");
            }
            Message::Eos { epoch } => {
                assert_eq!(epoch, 1);
                break;
            }
            other => panic!("message inattendu : {other:?}"),
        }
    }
    writer_thread.join().expect("writer_thread");
    assert_eq!(frame_count, 88, "88 images attendues depuis utsushi-decode confine AppContainer");
    drop(child);
}

// ---- Lot B : reanalyse VOL (utsushi_ipc::mpeg4) avant MFT, apres FLUSH et en cours de flux ----

struct VolBits {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl VolBits {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits: 0 }
    }
    fn put(&mut self, v: u32, n: u8) {
        for i in (0..n).rev() {
            self.cur = (self.cur << 1) | (((v >> i) & 1) as u8);
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.cur <<= 8 - self.bits;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

fn synth_vol(width: u16, height: u16, chroma: u8, bpp: u8, interlaced: bool, gmc: bool, qpel: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = VolBits::new();
    bw.put(0, 1);
    bw.put(1, 8);
    bw.put(1, 1);
    bw.put(2, 4); // verid = 2
    bw.put(1, 3);
    bw.put(1, 4);
    bw.put(1, 1); // vol_control_parameters
    bw.put(u32::from(chroma), 2);
    bw.put(0, 1);
    bw.put(0, 1);
    bw.put(0, 2); // rectangular
    bw.put(1, 1);
    bw.put(30_000, 16);
    bw.put(1, 1);
    bw.put(0, 1);
    bw.put(1, 1);
    bw.put(u32::from(width), 13);
    bw.put(1, 1);
    bw.put(u32::from(height), 13);
    bw.put(1, 1);
    bw.put(u32::from(interlaced), 1);
    bw.put(1, 1);
    bw.put(if gmc { 2 } else { 0 }, 2);
    if gmc {
        bw.put(0, 9);
    }
    let not_8 = bpp != 8;
    bw.put(u32::from(not_8), 1);
    if not_8 {
        bw.put(5, 4);
        bw.put(u32::from(bpp), 4);
    }
    bw.put(0, 1); // quant_type = 0
    bw.put(u32::from(qpel), 1);
    bw.put(1, 1); // complexity_estimation_disable = 1
    bw.put(1, 1); // resync_marker_disable = 1
    bw.put(0, 1); // data_partitioned = 0
    bw.put(0, 1); // newpred_enable = 0 (verid != 1)
    bw.put(0, 1); // reduced_resolution_vop_enable = 0 (verid != 1)
    bw.put(0, 1); // scalability = 0
    out.extend_from_slice(&bw.finish());
    out
}

#[test]
fn given_rejected_vol_on_stream_init_when_handled_then_mft_never_opened() {
    let cases: [(&str, Vec<u8>, u32, u32, ErrorCode); 8] = [
        ("VOL absent", vec![0x00, 0x00, 0x01, 0xB6, 0x00], 512, 272, ErrorCode::CorruptMedia),
        ("VOL tronque", vec![0x00, 0x00, 0x01, 0x20, 0x00], 512, 272, ErrorCode::CorruptMedia),
        ("QPel", synth_vol(512, 272, 1, 8, false, false, true), 512, 272, ErrorCode::UnsupportedProfile),
        ("GMC", synth_vol(512, 272, 1, 8, false, true, false), 512, 272, ErrorCode::UnsupportedProfile),
        ("Entrelace", synth_vol(512, 272, 1, 8, true, false, false), 512, 272, ErrorCode::UnsupportedProfile),
        ("10 bits", synth_vol(512, 272, 1, 10, false, false, false), 512, 272, ErrorCode::UnsupportedBitDepth),
        ("4:2:2", synth_vol(512, 272, 2, 8, false, false, false), 512, 272, ErrorCode::UnsupportedChroma),
        (
            "Dimensions VOL != StreamInit",
            synth_vol(640, 360, 1, 8, false, false, false),
            512,
            272,
            ErrorCode::CorruptMedia,
        ),
    ];

    for (label, vol, w, h, expected_code) in cases {
        let mut session = PacketSession::new();
        session.receive(&PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
        let init = StreamInit {
            epoch: 1,
            codec: Codec::Mpeg4Part2,
            width: w,
            height: h,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: vol,
        };
        session.receive(&PacketMessage::StreamInit(init.clone())).expect("StreamInit session");
        let err = CodecConfig::parse(init.codec, &init.codec_private)
            .and_then(|cfg| cfg.validate_stream_dimensions(init.width, init.height))
            .unwrap_err();
        assert_eq!(err.code, expected_code, "cas {label}");
    }
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_rejected_vol_on_stream_init_when_handled_with_gpu_then_mft_never_opened() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_adapter_luid()).expect("Gpu::new");

    let cases: [(&str, Vec<u8>, u32, u32, ErrorCode); 8] = [
        ("VOL absent", vec![0x00, 0x00, 0x01, 0xB6, 0x00], 512, 272, ErrorCode::CorruptMedia),
        ("VOL tronque", vec![0x00, 0x00, 0x01, 0x20, 0x00], 512, 272, ErrorCode::CorruptMedia),
        ("QPel", synth_vol(512, 272, 1, 8, false, false, true), 512, 272, ErrorCode::UnsupportedProfile),
        ("GMC", synth_vol(512, 272, 1, 8, false, true, false), 512, 272, ErrorCode::UnsupportedProfile),
        ("Entrelace", synth_vol(512, 272, 1, 8, true, false, false), 512, 272, ErrorCode::UnsupportedProfile),
        ("10 bits", synth_vol(512, 272, 1, 10, false, false, false), 512, 272, ErrorCode::UnsupportedBitDepth),
        ("4:2:2", synth_vol(512, 272, 2, 8, false, false, false), 512, 272, ErrorCode::UnsupportedChroma),
        (
            "Dimensions VOL != StreamInit",
            synth_vol(640, 360, 1, 8, false, false, false),
            512,
            272,
            ErrorCode::CorruptMedia,
        ),
    ];

    for (label, vol, w, h, expected_code) in cases {
        let mut decoder = PacketDecoder::new(&gpu);
        decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
        let err = decoder
            .handle_message(&PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Mpeg4Part2,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt601,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: vol,
            }))
            .unwrap_err();
        assert_eq!(err.code, expected_code, "cas {label}");
        assert!(decoder.mft().is_none(), "cas {label} : la MFT ne doit jamais etre ouverte");
    }
}

#[test]
fn given_repeated_vol_in_stream_and_after_flush_when_identical_accepted_when_different_refused_before_mft() {
    let _rt = Runtime::start().expect("MF runtime");

    let valid_vol = synth_vol(512, 272, 1, 8, false, false, false);
    let config = CodecConfig::parse(Codec::Mpeg4Part2, &valid_vol).expect("CodecConfig::parse valide");
    config.validate_stream_dimensions(512, 272).expect("validate_stream_dimensions");
    let vol_ref = config.mpeg4_vol.as_ref().expect("mpeg4_vol");

    let mut mft = Mpeg4sMft::open(512, 272).expect("Mpeg4sMft::open");
    mft.set_reference_vol(vol_ref).expect("set_reference_vol");

    // 1. VOL repete identique suivi d'un VOP : accepte par annexb et envoye une fois a ProcessInput.
    assert_eq!(mft.process_input_calls(), 0);
    let mut same_vol_pkt = valid_vol.clone();
    same_vol_pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
    let annexb = packet_to_annexb(&config, &same_vol_pkt, true).expect("packet_to_annexb identique");
    assert!(mft.try_push_input(&annexb, 0).expect("try_push_input identique"));
    let calls_after_valid = mft.process_input_calls();
    assert_eq!(calls_after_valid, 1, "un paquet valide doit incrementer ProcessInput");

    // 2. VOL repete different (dimensions) ou QPel/GMC en cours de flux : refuse AVANT tout envoi a la MFT.
    for (label, bad_vol) in [
        ("dimensions differentes", synth_vol(640, 360, 1, 8, false, false, false)),
        ("QPel mid-stream", synth_vol(512, 272, 1, 8, false, false, true)),
        ("GMC mid-stream", synth_vol(512, 272, 1, 8, false, true, false)),
    ] {
        let mut pkt = bad_vol;
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
        let err_annexb = packet_to_annexb(&config, &pkt, false).unwrap_err();
        assert_eq!(err_annexb.code, ErrorCode::UnsupportedProfile, "cas {label} (annexb)");
        assert_eq!(err_annexb.at, "mpeg4 vol changed", "cas {label} (annexb)");
        let err_mft = mft.try_push_input(&pkt, 33_367).unwrap_err();
        assert_eq!(err_mft.code, ErrorCode::UnsupportedProfile, "cas {label} (mft)");
        assert_eq!(err_mft.at, "mpeg4 vol changed", "cas {label} : doit echouer avant ProcessInput");
        assert_eq!(mft.process_input_calls(), calls_after_valid, "cas {label} : ProcessInput ne doit pas augmenter");
    }

    // 3. Vrai FLUSH (MFT_MESSAGE_COMMAND_FLUSH) + re-validation du VOL de reference.
    mft.set_reference_vol(vol_ref).expect("set_reference_vol epoque 2");
    mft.flush().expect("vrai FLUSH");
    assert_eq!(mft.process_input_calls(), calls_after_valid);

    // 4. Apres le vrai FLUSH : chaque refus (dimensions, QPel, GMC) echoue sans incrementer ProcessInput.
    for (label, bad_vol) in [
        ("dimensions post-flush", synth_vol(640, 360, 1, 8, false, false, false)),
        ("QPel post-flush", synth_vol(512, 272, 1, 8, false, false, true)),
        ("GMC post-flush", synth_vol(512, 272, 1, 8, false, true, false)),
    ] {
        let mut pkt = bad_vol;
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
        let err_annexb = packet_to_annexb(&config, &pkt, true).unwrap_err();
        assert_eq!(err_annexb.code, ErrorCode::UnsupportedProfile, "cas {label} (annexb)");
        let err_mft = mft.try_push_input(&pkt, 0).unwrap_err();
        assert_eq!(err_mft.code, ErrorCode::UnsupportedProfile, "cas {label} (mft)");
        assert_eq!(
            mft.process_input_calls(),
            calls_after_valid,
            "cas {label} : ProcessInput ne doit pas augmenter apres vrai FLUSH"
        );
    }

    // 5. Un paquet valide apres le vrai FLUSH est bien envoye a ProcessInput.
    let annexb_post_flush = packet_to_annexb(&config, &same_vol_pkt, true).expect("packet_to_annexb post-flush");
    assert!(mft.try_push_input(&annexb_post_flush, 0).expect("try_push_input post-flush"));
    let calls_post_flush_valid = mft.process_input_calls();
    assert_eq!(calls_post_flush_valid, calls_after_valid + 1);

    // 6. StreamInit epoque 3 avec VOL QPel : refuse par CodecConfig::parse avant FLUSH et sans appeler ProcessInput.
    let err = CodecConfig::parse(Codec::Mpeg4Part2, &synth_vol(512, 272, 1, 8, false, false, true)).unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProfile);
    assert_eq!(err.at, "mpeg4 vol qpel");
    assert_eq!(mft.process_input_calls(), calls_post_flush_valid);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_repeated_vol_in_stream_and_after_flush_with_gpu_then_packet_decoder_enforces_guard() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_adapter_luid()).expect("Gpu::new");

    let valid_vol = synth_vol(512, 272, 1, 8, false, false, false);
    let mut decoder = PacketDecoder::new(&gpu);
    decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
    decoder
        .handle_message(&PacketMessage::StreamInit(StreamInit {
            epoch: 1,
            codec: Codec::Mpeg4Part2,
            width: 512,
            height: 272,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: valid_vol.clone(),
        }))
        .expect("StreamInit valide");
    assert!(decoder.mft().is_some());

    // 1. VOL repete identique suivi d'un VOP : accepte et envoye une fois a ProcessInput.
    assert_eq!(decoder.mft().expect("mft").mpeg4s_process_input_calls(), 0);
    let mut same_vol_pkt = valid_vol.clone();
    same_vol_pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
    assert!(
        decoder
            .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                epoch: 1,
                pts_us: 0,
                dts_us: None,
                is_keyframe: true,
                discontinuity: false,
                data: same_vol_pkt.clone(),
            }))
            .is_ok()
    );
    let calls_after_valid = decoder.mft().expect("mft").mpeg4s_process_input_calls();
    assert_eq!(calls_after_valid, 1, "un paquet valide doit incrementer ProcessInput");

    // 2. VOL repete different (dimensions) ou QPel/GMC en cours de flux : refuse AVANT tout envoi a la MFT.
    for (label, bad_vol) in [
        ("dimensions differentes", synth_vol(640, 360, 1, 8, false, false, false)),
        ("QPel mid-stream", synth_vol(512, 272, 1, 8, false, false, true)),
        ("GMC mid-stream", synth_vol(512, 272, 1, 8, false, true, false)),
    ] {
        let mut pkt = bad_vol;
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
        let err = decoder
            .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                epoch: 1,
                pts_us: 33_367,
                dts_us: None,
                is_keyframe: true,
                discontinuity: false,
                data: pkt,
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedProfile, "cas {label}");
        assert_eq!(err.at, "mpeg4 vol changed", "cas {label} : doit echouer avant push_packet MFT");
        assert_eq!(
            decoder.mft().expect("mft").mpeg4s_process_input_calls(),
            calls_after_valid,
            "cas {label} : ProcessInput ne doit pas augmenter"
        );
    }

    // 3. Vrai FLUSH via StreamInit valide (epoque 2) : reset_for_seek -> MFT_MESSAGE_COMMAND_FLUSH.
    decoder
        .handle_message(&PacketMessage::StreamInit(StreamInit {
            epoch: 2,
            codec: Codec::Mpeg4Part2,
            width: 512,
            height: 272,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: valid_vol.clone(),
        }))
        .expect("StreamInit valide epoque 2 (vrai FLUSH)");
    assert_eq!(decoder.mft().expect("mft").mpeg4s_process_input_calls(), calls_after_valid);

    // 4. Apres le vrai FLUSH : chaque refus (dimensions, QPel, GMC) echoue sans incrementer ProcessInput.
    for (label, bad_vol) in [
        ("dimensions post-flush", synth_vol(640, 360, 1, 8, false, false, false)),
        ("QPel post-flush", synth_vol(512, 272, 1, 8, false, false, true)),
        ("GMC post-flush", synth_vol(512, 272, 1, 8, false, true, false)),
    ] {
        let mut pkt = bad_vol;
        pkt.extend_from_slice(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00]);
        let err = decoder
            .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                epoch: 2,
                pts_us: 0,
                dts_us: None,
                is_keyframe: true,
                discontinuity: true,
                data: pkt,
            }))
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedProfile, "cas {label}");
        assert_eq!(
            decoder.mft().expect("mft").mpeg4s_process_input_calls(),
            calls_after_valid,
            "cas {label} : ProcessInput ne doit pas augmenter apres vrai FLUSH"
        );
    }

    // 5. Un paquet valide apres le vrai FLUSH est bien envoye a ProcessInput.
    assert!(
        decoder
            .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                epoch: 2,
                pts_us: 0,
                dts_us: None,
                is_keyframe: true,
                discontinuity: true,
                data: same_vol_pkt,
            }))
            .is_ok()
    );
    let calls_post_flush_valid = decoder.mft().expect("mft").mpeg4s_process_input_calls();
    assert_eq!(calls_post_flush_valid, calls_after_valid + 1);

    // 6. StreamInit epoque 3 avec VOL QPel : refuse avant FLUSH et sans appeler ProcessInput.
    let err = decoder
        .handle_message(&PacketMessage::StreamInit(StreamInit {
            epoch: 3,
            codec: Codec::Mpeg4Part2,
            width: 512,
            height: 272,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: synth_vol(512, 272, 1, 8, false, false, true),
        }))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsupportedProfile);
    assert_eq!(err.at, "mpeg4 vol qpel");
    assert_eq!(decoder.mft().expect("mft").mpeg4s_process_input_calls(), calls_post_flush_valid);
}

#[test]
fn given_split_mpeg4_header_across_packets_when_checked_then_all_offsets_and_b5_detected() {
    // 3 decoupages possibles d'un start code VOL (00 00 01 20..=2F).
    assert!(has_split_mpeg4_header(&[0xAA, 0x00], &[0x00, 0x01, 0x20, 0x08]));
    assert!(has_split_mpeg4_header(&[0x00, 0x00], &[0x01, 0x20, 0x08]));
    assert!(has_split_mpeg4_header(&[0x00, 0x00, 0x01], &[0x20, 0x08]));
    assert!(has_split_mpeg4_header(&[0x00, 0x00, 0x01], &[0x2F, 0x08]));
    // Start code Visual Object (00 00 01 B5) coupe sur les 3 decoupages.
    assert!(has_split_mpeg4_header(&[0x00], &[0x00, 0x01, 0xB5, 0x09]));
    assert!(has_split_mpeg4_header(&[0x00, 0x00], &[0x01, 0xB5, 0x09]));
    assert!(has_split_mpeg4_header(&[0x00, 0x00, 0x01], &[0xB5, 0x09]));
    // Cas negatifs : VOP (B6) autorise, queue vide, paquets normaux, start code complet dans un seul paquet.
    assert!(!has_split_mpeg4_header(&[0x00, 0x00, 0x01], &[0xB6, 0x00]));
    assert!(!has_split_mpeg4_header(&[], &[0x00, 0x00, 0x01, 0x20]));
    assert!(!has_split_mpeg4_header(&[0x00, 0x00, 0x01], &[]));
    assert!(!has_split_mpeg4_header(&[0x12, 0x34, 0x56], &[0x00, 0x00, 0x01, 0x20]));
}

#[test]
fn given_split_vol_start_code_across_two_packets_when_pushed_to_mft_then_refused_and_flush_resets_tail() {
    let _rt = Runtime::start().expect("MF runtime");
    let vol_ref = synth_vol(512, 272, 1, 8, false, false, false);
    let vol_other = synth_vol(640, 360, 1, 8, false, false, false);

    // 1. Les 3 decoupages (00 | 00 01 20, 00 00 | 01 20, 00 00 01 | 20) sont refuses avant ProcessInput.
    for split in [1usize, 2, 3] {
        let mut mft = Mpeg4sMft::open(512, 272).expect("open Mpeg4sMft");
        let parsed_ref = utsushi_ipc::mpeg4::find_and_parse_vol(&vol_ref).expect("parse vol_ref");
        mft.set_reference_vol(&parsed_ref).expect("set_reference_vol");

        let mut p1 = vec![0x00, 0x00, 0x01, 0xB6, 0x50];
        p1.extend_from_slice(&vol_other[..split]);
        let p2 = &vol_other[split..];

        assert!(mft.try_push_input(&p1, 0).expect("p1 accepted"));
        let calls_before = mft.process_input_calls();
        assert_eq!(calls_before, 1);
        let err = mft.try_push_input(p2, 33_367).unwrap_err();
        assert_eq!(err.code, ErrorCode::CorruptMedia, "split={split}");
        assert_eq!(err.at, "mpeg4 split header across packets", "split={split}");
        assert_eq!(mft.process_input_calls(), calls_before, "split={split} : ProcessInput ne doit pas augmenter");
    }

    // 2. Coupure sur 3 paquets courts ([0x00], [0x00], [0x01, 0x20, ...]) egalement refusee.
    {
        let mut mft = Mpeg4sMft::open(512, 272).expect("open Mpeg4sMft");
        let parsed_ref = utsushi_ipc::mpeg4::find_and_parse_vol(&vol_ref).expect("parse vol_ref");
        mft.set_reference_vol(&parsed_ref).expect("set_reference_vol");
        assert!(mft.try_push_input(&[0x00], 0).expect("p1"));
        assert!(mft.try_push_input(&[0x00], 33_367).expect("p2"));
        let calls_before = mft.process_input_calls();
        let err = mft.try_push_input(&vol_other[2..], 66_734).unwrap_err();
        assert_eq!(err.code, ErrorCode::CorruptMedia);
        assert_eq!(err.at, "mpeg4 split header across packets");
        assert_eq!(mft.process_input_calls(), calls_before);
    }

    // 3. Apres flush(), la queue est reinitialisee : un paquet commencant par 0x20 n'est plus
    // combine avec le 00 00 01 d'avant le seek.
    {
        let mut mft = Mpeg4sMft::open(512, 272).expect("open Mpeg4sMft");
        let parsed_ref = utsushi_ipc::mpeg4::find_and_parse_vol(&vol_ref).expect("parse vol_ref");
        mft.set_reference_vol(&parsed_ref).expect("set_reference_vol");
        assert!(mft.try_push_input(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x01], 0).expect("pre-flush"));
        mft.flush().expect("flush");
        let res = mft.try_push_input(&[0x20, 0x00, 0x00], 33_367);
        assert!(
            !matches!(res, Err(ref e) if e.at == "mpeg4 split header across packets"),
            "flush doit reinitialiser la queue de jonction : {res:?}"
        );
    }
}

/// CF6b-4 (DLL `mp4sdecd.dll` absente, Windows N) sur le chemin complet `packet_bridge` :
/// `run_bridge_with_channel` renvoie immediatement `Message::Error { code: ErrorCode::DecoderFailed }`
/// sur le tube de controle, sans blocage ni boucle de relance.
#[test]
#[ignore = "exige un GPU D3D11 (scripts/verify.ps1)"]
fn cf6b4_given_missing_mp4sdecd_dll_in_packet_bridge_then_reports_decoder_failed_immediately() {
    use std::io::Cursor;
    use utsushi_ipc::{read_message, write_message};
    use utsushi_media::mft_mpeg4s::Mpeg4sDllOverrideGuard;
    use utsushi_media::packet_bridge::{BridgeConfig, run_bridge_with_channel};

    let _rt = Runtime::start().expect("MF runtime");
    let luid = default_adapter_luid();

    // Flux de controle via tube OS (reste ouvert pendant l'init du decodeur).
    let (ctrl_rx, mut ctrl_tx) = std::io::pipe().expect("ctrl pipe");
    write_message(&mut ctrl_tx, &Message::Hello { role: Role::Main }).expect("write Hello");
    write_message(&mut ctrl_tx, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).expect("write Open");

    // Flux de paquets : Hello + StreamInit Mpeg4Part2 avec VOL valide.
    let vol = synth_vol(512, 272, 1, 8, false, false, false);
    let (pkt_rx, mut pkt_tx) = std::io::pipe().expect("pkt pipe");
    write_packet_message(&mut pkt_tx, &PacketMessage::Hello { role: Role::Analyze }).expect("write pkt Hello");
    write_packet_message(
        &mut pkt_tx,
        &PacketMessage::StreamInit(StreamInit {
            epoch: 1,
            codec: Codec::Mpeg4Part2,
            width: 512,
            height: 272,
            matrix: ColorMatrix::Bt601,
            full_range: false,
            sar: Sar::new(1, 1),
            rotation: Rotation::Deg0,
            codec_private: vol,
        }),
    )
    .expect("write StreamInit");

    let mut ctrl_out = Vec::new();
    let t0 = Instant::now();
    let outcome = {
        let _guard = Mpeg4sDllOverrideGuard::set("zz_test_missing_mp4sdecd.dll");
        run_bridge_with_channel(
            BridgeConfig { luid, hevc_store_dir: None },
            None,
            ctrl_rx,
            &mut ctrl_out,
            pkt_rx,
            Some(Vec::<u8>::new()),
        )
    };
    drop(ctrl_tx);
    drop(pkt_tx);
    assert!(t0.elapsed() < Duration::from_secs(5), "aucun blocage attendu : {:?}", t0.elapsed());
    assert!(outcome.is_err(), "le pont doit echouer quand mp4sdecd.dll est absente");

    // Lire les messages emis sur le tube de controle : Hello(Decode) puis Error(DecoderFailed).
    let mut reader = Cursor::new(ctrl_out);
    let mut messages = Vec::new();
    while let Ok(Some(msg)) = read_message(&mut reader) {
        messages.push(msg);
    }
    assert!(
        messages.iter().any(|m| matches!(m, Message::Error { code: ErrorCode::DecoderFailed })),
        "ErrorCode::DecoderFailed attendu sur le tube de controle, recu : {messages:?}"
    );
}

/// Point 1 + Point 5 : sans VOL de reference pose par `set_reference_vol`, aucun `ProcessInput` ne doit
/// jamais etre appele (meme si le paquet ne contient pas de VOL, `NotFound` n'est jamais ignore).
#[test]
fn given_no_reference_vol_when_try_push_input_called_then_refused_before_process_input() {
    let _rt = Runtime::start().expect("MF runtime");
    assert_eq!(MAX_MPEG4S_OUTPUT_TYPES, 64);
    let mut mft = Mpeg4sMft::open(512, 272).expect("open Mpeg4sMft");
    assert_eq!(mft.process_input_calls(), 0);
    let err = mft.try_push_input(&[0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x00], 0).unwrap_err();
    assert_eq!(err.code, ErrorCode::CorruptMedia);
    assert_eq!(err.at, "mpeg4 reference vol missing");
    assert_eq!(mft.process_input_calls(), 0);
}

/// Point 7 :
/// 1. Echec de `ProcessInput` (apres `begin_drain` sur paquet finissant par `00 00 01`) suivi de `flush` :
///    `prev_tail` n'est pas pollue et un paquet valide commencant par `0x20` passe apres `flush`.
/// 2. Flux Xvid dont les paquets se terminent par du bourrage `0x00` / `0x00 0x00` suivis d'un VOP normal
///    (`00 00 01 B6 ...`) : reste entierement lisible et decodable.
#[test]
fn given_process_input_failure_then_flush_and_trailing_zero_padding_then_stream_stays_readable() {
    let _rt = Runtime::start().expect("MF runtime");
    let vol_ref = synth_vol(512, 272, 1, 8, false, false, false);
    let parsed_ref = utsushi_ipc::mpeg4::find_and_parse_vol(&vol_ref).expect("parse vol_ref");

    // 1. Echec / refus ProcessInput apres begin_drain sur paquet finissant par `00 00 01`, puis FLUSH.
    {
        let mut mft = Mpeg4sMft::open(512, 272).expect("open Mpeg4sMft");
        mft.set_reference_vol(&parsed_ref).expect("set_reference_vol");
        mft.begin_drain().expect("begin_drain");
        let trailing_sc = [0x00, 0x00, 0x01, 0xB6, 0x00, 0x00, 0x01];
        let push_res = mft.try_push_input(&trailing_sc, 0);
        // Apres drain, ProcessInput peut retourner Err ou Ok(false) ; dans tous les cas on flush ensuite.
        let _ = push_res;
        mft.flush().expect("flush post-drain");
        let after = mft.try_push_input(&[0x20, 0x00, 0x00], 33_367);
        assert!(
            !matches!(after, Err(ref e) if e.at == "mpeg4 split header across packets"),
            "prev_tail ne doit pas etre pollue apres echec + flush : {after:?}"
        );
    }

    // 2. Bourrage `0x00` et `0x00 0x00` en fin de paquet suivi d'un VOP normal `00 00 01 B6 ...` :
    //    ne doit jamais declencher `has_split_mpeg4_header` ni echouer au decodage.
    assert!(!has_split_mpeg4_header(&[0xAA, 0x00], &[0x00, 0x00, 0x01, 0xB6, 0x50]));
    assert!(!has_split_mpeg4_header(&[0x00, 0x00], &[0x00, 0x00, 0x01, 0xB6, 0x50]));
    assert!(!has_split_mpeg4_header(&[0x00, 0x00, 0x00], &[0x00, 0x00, 0x01, 0xB6, 0x50]));

    if let Some(avi) = generate_synth_xvid_avi() {
        let packets = parse_synth_avi_video_packets(&avi);
        assert!(packets.len() >= 10);
        let first_vol = utsushi_ipc::mpeg4::find_and_parse_vol(&packets[0].data).expect("VOL Xvid");
        let mut mft = Mpeg4sMft::open(first_vol.width, first_vol.height).expect("open Mpeg4sMft Xvid");
        mft.set_reference_vol(&first_vol).expect("set_reference_vol Xvid");
        let mut decoded = 0usize;
        for (i, pkt) in packets.iter().take(15).enumerate() {
            let mut padded = pkt.data.clone();
            // Ajoute 1 ou 2 octets 0x00 en fin de paquet (padding courant sur flux Xvid/AVI).
            padded.extend_from_slice(if i % 2 == 0 { &[0x00] } else { &[0x00, 0x00] });
            let pts_us = (pkt.index as i64) * 33_367;
            loop {
                if mft.try_push_input(&padded, pts_us).expect("paquet avec bourrage 00 accepte") {
                    break;
                }
                while mft.pull_one_output().expect("pull").is_some() {
                    decoded += 1;
                }
            }
            while mft.pull_one_output().expect("pull").is_some() {
                decoded += 1;
            }
        }
        mft.begin_drain().expect("drain");
        while mft.pull_one_output().expect("pull drain").is_some() {
            decoded += 1;
        }
        assert!(decoded >= 10, "flux Xvid avec bourrage 00 en fin de paquet doit decoder (recu {decoded})");
    }
}

/// F.6b.4 : dimensions Xvid non multiples de 16 (`640x358`, `636x476`) et multiple de 16 (`624x352`).
/// Verifie que `System32\mp4sdecd.dll` annonce la taille exacte (sans arrondi au multiple de 16)
/// et que `PacketDecoder` (upload NV12 -> D3D11) decode toutes les images avec PTS monotones.
#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn given_non_mod16_and_mod16_xvid_dimensions_when_decoded_then_exact_nv12_and_monotonic_pts() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_adapter_luid()).expect("Gpu::new");

    for (w, h) in [(624u32, 352u32), (640, 358), (636, 476)] {
        let dir = std::env::temp_dir().join(format!("utsushi-f6b4-dim-{w}x{h}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("ZZ-TEST-xvid-{w}x{h}.avi"));
        let Ok(status) = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={w}x{h}:rate=25:duration=1"),
                "-c:v",
                "libxvid",
                "-vtag",
                "XVID",
                "-bf",
                "2",
                "-g",
                "25",
                "-b:v",
                "500k",
                "-an",
            ])
            .arg(&path)
            .status()
        else {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("ffmpeg/libxvid absent : test dimensions non-mod16 ignore");
            return;
        };
        if !status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("ffmpeg/libxvid indisponible pour {w}x{h} : test ignore");
            return;
        }
        let avi = std::fs::read(&path).expect("read synth avi");
        let _ = std::fs::remove_dir_all(&dir);

        let packets = parse_synth_avi_video_packets(&avi);
        assert!(packets.len() >= 20, "{w}x{h} : trop peu de paquets ({})", packets.len());
        let vol = utsushi_ipc::mpeg4::find_and_parse_vol(&packets[0].data).expect("VOL valide");
        assert_eq!((vol.width, vol.height), (w, h), "dimensions VOL exactes attendues");

        let mut decoder = PacketDecoder::new(&gpu);
        decoder.handle_message(&PacketMessage::Hello { role: Role::Analyze }).expect("Hello");
        decoder
            .handle_message(&PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Mpeg4Part2,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt601,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: packets[0].data[..packets[0].data.len().min(64)].to_vec(),
            }))
            .expect("StreamInit dimensions exactes");

        let mut frames = Vec::new();
        for pkt in &packets {
            let out = decoder
                .handle_message(&PacketMessage::VideoPacket(VideoPacket {
                    epoch: 1,
                    pts_us: (pkt.index as i64) * 40_000,
                    dts_us: None,
                    is_keyframe: pkt.is_keyframe,
                    discontinuity: false,
                    data: pkt.data.clone(),
                }))
                .expect("VideoPacket");
            frames.extend(out);
        }
        frames.extend(decoder.handle_message(&PacketMessage::Eos { epoch: 1 }).expect("Eos"));
        assert!(frames.len() >= 20, "{w}x{h} : trop peu d'images decodees ({})", frames.len());
        for pair in frames.windows(2) {
            assert!(
                pair[1].pts_us >= pair[0].pts_us,
                "{w}x{h} : inversion PTS ({} -> {})",
                pair[0].pts_us,
                pair[1].pts_us,
            );
        }
    }
}

// ---- Correctif resync_marker B-VOP (8 tranches, 3 images B, Y et UV) ----

/// Critere 1 : une video fictive a 8 tranches et 3 images B decodee par `mp4sdecd.dll`
/// ne doit perdre aucune image ni presenter d'image B fausse (luma Y et chroma UV).
#[test]
fn given_mpeg4_avi_8_slices_3_bframes_when_decoded_by_mp4sdecd_then_all_frames_match_y_and_uv() {
    let w = 320u32;
    let h = 240u32;
    let dir = std::env::temp_dir().join(format!("utsushi-bvop-resync-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    struct CleanDir(PathBuf);
    impl Drop for CleanDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _guard = CleanDir(dir.clone());

    let avi_path = dir.join("ZZ-TEST-8slices-3b.avi");
    let raw_path = dir.join("ZZ-TEST-8slices-3b-ref.nv12");

    let enc = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=1",
            "-c:v",
            "mpeg4",
            "-vtag",
            "XVID",
            "-bf",
            "3",
            "-slices",
            "8",
            "-g",
            "25",
            "-b:v",
            "800k",
            "-an",
        ])
        .arg(&avi_path)
        .status();
    let Ok(enc_status) = enc else {
        eprintln!("ffmpeg absent : test resync_marker B-VOP ignore");
        return;
    };
    assert!(enc_status.success(), "encodage ffmpeg 8 tranches 3 B-frames echoue");

    let dec = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(&avi_path)
        .args(["-f", "rawvideo", "-pix_fmt", "nv12"])
        .arg(&raw_path)
        .status()
        .expect("decodage reference ffmpeg");
    assert!(dec.success(), "decodage reference ffmpeg echoue");

    let avi = std::fs::read(&avi_path).expect("read avi");
    let ref_nv12 = std::fs::read(&raw_path).expect("read ref nv12");
    let packets = parse_synth_avi_video_packets(&avi);
    assert!(!packets.is_empty(), "aucun paquet video AVI");

    let vol = utsushi_ipc::mpeg4::find_and_parse_vol(&packets[0].data).expect("VOL valide");
    assert_eq!((vol.width, vol.height), (w, h));

    let b_vop_count = packets
        .iter()
        .filter(|p| {
            utsushi_ipc::mpeg4::parse_vop_header(&vol, &p.data)
                .is_some_and(|h| h.coding_type == utsushi_ipc::mpeg4::VopType::B && h.coded)
        })
        .count();
    assert!(b_vop_count >= 12, "attendu au moins 12 B-VOP codes, obtenu {b_vop_count}");

    let frame_bytes = (w * h * 3 / 2) as usize;
    assert_eq!(ref_nv12.len() % frame_bytes, 0);
    let ref_frame_count = ref_nv12.len() / frame_bytes;
    assert_eq!(ref_frame_count, 25, "attendu 25 images de reference");

    let _rt = Runtime::start().expect("MF runtime");
    let mut mft = Mpeg4sMft::open(w, h).expect("Mpeg4sMft::open");
    mft.set_reference_vol(&vol).expect("set_reference_vol");

    let mut decoded = Vec::new();
    for pkt in &packets {
        let pts_us = (pkt.index as i64) * 40_000;
        loop {
            if mft.try_push_input(&pkt.data, pts_us).expect("try_push_input") {
                break;
            }
            if let Some(frame) = mft.pull_one_output().expect("pull_one_output") {
                decoded.push(frame);
            }
        }
        while let Some(frame) = mft.pull_one_output().expect("pull_one_output") {
            decoded.push(frame);
        }
    }
    mft.begin_drain().expect("begin_drain");
    while let Some(frame) = mft.pull_one_output().expect("pull_one_output drain") {
        decoded.push(frame);
    }

    assert_eq!(
        decoded.len(),
        ref_frame_count,
        "perte d'images : decode={}, reference={}",
        decoded.len(),
        ref_frame_count
    );

    let y_len = (w * h) as usize;
    let uv_rows = (h / 2) as usize;
    let mut max_mae_y = 0.0f64;
    let mut max_mae_uv = 0.0f64;
    for (idx, frame) in decoded.iter().enumerate() {
        let ref_slice = &ref_nv12[idx * frame_bytes..(idx + 1) * frame_bytes];
        let ref_y = &ref_slice[..y_len];
        let ref_uv = &ref_slice[y_len..];
        let stride = frame.row_pitch as usize;

        let mut sum_y = 0u64;
        for row in 0..(h as usize) {
            let dec_row = &frame.data[row * stride..row * stride + (w as usize)];
            let r_row = &ref_y[row * (w as usize)..(row + 1) * (w as usize)];
            for (&a, &b) in dec_row.iter().zip(r_row.iter()) {
                sum_y += u64::from(a.abs_diff(b));
            }
        }
        let mae_y = sum_y as f64 / (y_len as f64);

        let uv_offset = (h as usize) * stride;
        let mut sum_uv = 0u64;
        for row in 0..uv_rows {
            let dec_row = &frame.data[uv_offset + row * stride..uv_offset + row * stride + (w as usize)];
            let r_row = &ref_uv[row * (w as usize)..(row + 1) * (w as usize)];
            for (&a, &b) in dec_row.iter().zip(r_row.iter()) {
                sum_uv += u64::from(a.abs_diff(b));
            }
        }
        let mae_uv = sum_uv as f64 / ((w as usize * uv_rows) as f64);

        max_mae_y = max_mae_y.max(mae_y);
        max_mae_uv = max_mae_uv.max(mae_uv);

        assert!(
            mae_y < 2.0 && mae_uv < 2.0,
            "image {idx} corrompue (8 tranches / 3 B-frames) : MAE Y={mae_y:.2}, MAE UV={mae_uv:.2}"
        );
    }

    // Mesure du cout CPU de `adapt_bvop_resync_markers` sur les vrais paquets (par paquet et par image B).
    let rounds = 200usize;
    let t0 = Instant::now();
    let mut adapted_bytes = 0usize;
    for _ in 0..rounds {
        for pkt in &packets {
            let out = utsushi_ipc::mpeg4::adapt_bvop_resync_markers(&vol, &pkt.data);
            adapted_bytes = adapted_bytes.wrapping_add(out.len());
        }
    }
    let elapsed_us = t0.elapsed().as_secs_f64() * 1_000_000.0;
    let us_per_pkt = elapsed_us / ((rounds * packets.len()) as f64);
    let us_per_bvop = elapsed_us / ((rounds * b_vop_count) as f64);
    assert!(adapted_bytes > 0);
    eprintln!(
        "8 tranches / 3 B-frames : {} images decodees ({b_vop_count} B-VOP), max MAE Y={max_mae_y:.3}, max MAE UV={max_mae_uv:.3}, cout={us_per_pkt:.2} us/paquet ({us_per_bvop:.2} us/B-VOP)",
        decoded.len()
    );
}

/// Retour T2 (update_tail) :
/// GIVEN un paquet B-VOP reecrit dont le stuffing terminal `0x7F` est absorbe pour finir par `00 00`
/// WHEN le paquet suivant commence par `01 20` (VOL), puis par `01 B5` (Visual Object)
/// THEN `try_push_input` refuse avec `mpeg4 split header across packets`.
#[test]
fn given_rewritten_bvop_ending_with_00_00_when_next_packet_starts_with_vol_or_b5_then_split_header_refused() {
    let _rt = Runtime::start().expect("MF runtime");

    let mut vol_bytes = vec![0x00, 0x00, 0x01, 0x20];
    let mut vb = VolBits::new();
    vb.put(0, 1);
    vb.put(1, 8);
    vb.put(1, 1);
    vb.put(2, 4); // verid = 2
    vb.put(1, 3);
    vb.put(1, 4);
    vb.put(0, 1); // vol_control_parameters = 0
    vb.put(0, 2); // rectangular
    vb.put(1, 1);
    vb.put(25, 16); // vop_time_increment_resolution = 25 (5 bits)
    vb.put(1, 1);
    vb.put(0, 1); // fixed_vop_rate = 0
    vb.put(1, 1);
    vb.put(320, 13);
    vb.put(1, 1);
    vb.put(240, 13);
    vb.put(1, 1);
    vb.put(0, 1); // interlaced = 0
    vb.put(1, 1); // obmc_disable = 1
    vb.put(0, 2); // sprite_enable = 0
    vb.put(0, 1); // not_8_bit = 0 (quant_precision = 5)
    vb.put(0, 1); // quant_type = 0
    vb.put(0, 1); // quarter_sample = 0
    vb.put(1, 1); // complexity_estimation_disable = 1
    vb.put(0, 1); // resync_marker_disable = 0
    vb.put(0, 1); // data_partitioned = 0
    vb.put(0, 1); // newpred_enable = 0
    vb.put(0, 1); // reduced_resolution_vop_enable = 0
    vb.put(0, 1); // scalability = 0
    vol_bytes.extend_from_slice(&vb.finish());
    let vol = utsushi_ipc::mpeg4::find_and_parse_vol(&vol_bytes).expect("parse VOL");
    assert!(!vol.resync_marker_disable);

    // B-VOP fcode=(1,1) avec 1 tranche finissant par `81 00 00 7F` :
    // apres reecriture (decalage 1 bit + absorption de `7F`), le payload finit par `02 00 00`.
    let mut bw = VolBits::new();
    bw.put(0x0000_01B6, 32);
    bw.put(2, 2); // B-VOP
    bw.put(0, 1); // modulo_time_base = 0
    bw.put(1, 1); // marker
    bw.put(1, 5); // vop_time_increment
    bw.put(1, 1); // marker
    bw.put(1, 1); // vop_coded = 1
    bw.put(0, 3); // intra_dc_vlc_thr
    bw.put(4, 5); // vop_quant = 4
    bw.put(1, 3); // fcode_fwd = 1
    bw.put(1, 3); // fcode_bwd = 1
    bw.put(0b1011, 4);
    bw.put(0, 1);
    while bw.bits != 0 {
        bw.put(1, 1);
    }
    // Tranche 1 : 18 + 9 + 5 + 1 + 7 = 40 bits (aligne sur octet).
    bw.put(0, 17);
    bw.put(1, 1);
    bw.put(40, 9);
    bw.put(5, 5);
    bw.put(0, 1);
    bw.put(0b101_0101, 7);
    bw.put(0x81, 8);
    bw.put(0x00, 8);
    bw.put(0x00, 8);
    bw.put(0x7F, 8);
    let pkt1 = bw.finish();

    assert!(pkt1.ends_with(&[0x00, 0x00, 0x7F]), "pkt1 doit finir par 00 00 7F");
    let adapted = utsushi_ipc::mpeg4::adapt_bvop_resync_markers(&vol, &pkt1);
    assert!(matches!(adapted, std::borrow::Cow::Owned(_)), "pkt1 doit etre reecrit (Cow::Owned)");
    assert!(adapted.ends_with(&[0x00, 0x00]), "le payload reecrit doit finir par 00 00");

    for (label, next_pkt) in
        [("VOL 01 20", &[0x01u8, 0x20, 0x00, 0x00][..]), ("VisualObject 01 B5", &[0x01u8, 0xB5, 0x09, 0x00][..])]
    {
        let mut mft = Mpeg4sMft::open(320, 240).expect("open Mpeg4sMft");
        mft.set_reference_vol(&vol).expect("set_reference_vol");
        let pushed = mft.try_push_input(&pkt1, 0).expect("pkt1 doit etre accepte par ProcessInput");
        assert!(pushed, "pkt1 doit etre accepte (Ok(true))");

        let err = mft
            .try_push_input(next_pkt, 40_000)
            .expect_err(&format!("{label} a cheval sur 00 00 reecrit doit etre refuse"));
        assert_eq!(err.code, ErrorCode::CorruptMedia, "{label}: mauvais code erreur");
        assert_eq!(err.at, "mpeg4 split header across packets", "{label}: mauvais motif erreur");
    }
}
