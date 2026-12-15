//! Critères du sous-lot F.2d.2 (`docs/LOT-FORMATS.md`, section F.2d) :
//! - CF2d.2-1 : pont dans `utsushi-decode` (confiné `utsushi.decode`, `Policies::STRICT`) entre
//!   le canal de paquets v1 et le pool GPU `utsushi-ipc` v3 (`PoolInit` NV12, `FrameReady`,
//!   `FrameRelease`, `Seek` précis et image clé, `Step`, `Stats` = 0 C75, `Eos`), avec filtrage
//!   HEVC open-GOP (`CRA` + `RASL`) au seek sans inversion PTS ni faux `CorruptMedia`.
//! - CF2d.2-2 : erreurs et sécurité (confinement obligatoire, poignées invalides, trames v1
//!   malformées / mauvaise version, `--hevc-store-dir` hors `WindowsApps`, MFT hors liste blanche,
//!   0 fuite de poignée côté principal).

mod commun;

use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use commun::{WAIT, default_luid, video};
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_ITEMS, PACKET_MAGIC, PacketKind, PacketMessage, StreamInit, VideoPacket, read_packet_message,
    write_packet_message,
};
use utsushi_ipc::{
    Codec, ColorMatrix, ErrorCode, Message, PixelFormat, Role, Rotation, SeekMode, read_message, write_message,
};
use utsushi_media::Runtime;
use utsushi_media::annexb::{
    CodecConfig, HEVC_NAL_CRA_NUT, HEVC_NAL_RADL_R, HEVC_NAL_RASL_N, HEVC_NAL_RASL_R, HEVC_NAL_TRAIL_R,
    HevcOpenGopFilter, hevc_nal_unit_type,
};
use utsushi_media::handle_stream::take_handed_pipe;
use utsushi_media::mft::{ALLOWED_HEVC_APPX_FAMILIES, query_verified_appx_package};
use utsushi_media::packet_bridge::{BridgeConfig, run_bridge_with_channel};
use utsushi_media::parse_args;
use utsushi_media::synth::{Spec, VideoCodec};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

fn ensure_mf_runtime() {
    static MF_RUNTIME: OnceLock<Runtime> = OnceLock::new();
    let _ = MF_RUNTIME.get_or_init(|| Runtime::start().expect("Media Foundation"));
}

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY : `GetCurrentProcess` retourne une pseudo-poignée valide ; `count` est local.
    #[allow(unsafe_code)]
    unsafe {
        GetProcessHandleCount(GetCurrentProcess(), &mut count).expect("GetProcessHandleCount");
    }
    count
}

fn make_hevc_nalu(nal_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut nal = Vec::with_capacity(2 + payload.len());
    nal.push((nal_type & 0x3F) << 1);
    nal.push(0x01); // temporal_id_plus1 = 1
    nal.extend_from_slice(payload);
    let mut out = Vec::with_capacity(4 + nal.len());
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    out.extend_from_slice(&nal);
    out
}

fn minimal_hvcc() -> Vec<u8> {
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1; // configurationVersion
    hvcc[21] = 0xFF; // lengthSizeMinusOne = 3 (4 octets)
    hvcc[22] = 1; // numOfArrays = 1 (VPS fictif)
    hvcc.push(32); // NAL_VPS
    hvcc.extend_from_slice(&1u16.to_be_bytes()); // numNalus = 1
    let vps = [32u8 << 1, 0x01, 0xAA, 0xBB];
    hvcc.extend_from_slice(&(vps.len() as u16).to_be_bytes());
    hvcc.extend_from_slice(&vps);
    hvcc
}

fn minimal_avcc() -> Vec<u8> {
    vec![
        0x01, 0x64, 0x00, 0x28, 0xFF, // version, profile, compat, level, nal_length_size=4
        0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x28, // 1 SPS
        0x01, 0x00, 0x02, 0x68, 0xEE, // 1 PPS
    ]
}

// --- CF2d.2-1 : filtrage HEVC open-GOP CRA + RASL (sans GPU, actif en CI) -----------------------

#[test]
fn cf2d2_1_given_hevc_open_gop_cra_and_rasl_after_discontinuity_when_filtered_then_rasl_skipped_until_trailing() {
    let cfg = CodecConfig::parse(Codec::Hevc, &minimal_hvcc()).expect("hvcC valide");
    let mut filter = HevcOpenGopFilter::new();

    // Vérification du décodage de type NALU HEVC.
    assert_eq!(hevc_nal_unit_type(&[HEVC_NAL_CRA_NUT << 1, 0x01]), Some(HEVC_NAL_CRA_NUT));
    assert_eq!(hevc_nal_unit_type(&[HEVC_NAL_RASL_N << 1, 0x01]), Some(HEVC_NAL_RASL_N));
    assert_eq!(hevc_nal_unit_type(&[HEVC_NAL_RASL_R << 1, 0x01]), Some(HEVC_NAL_RASL_R));
    assert_eq!(hevc_nal_unit_type(&[0x00]), None);

    // 1. Après discontinuité (ouverture ou seek) : CRA passe et arme le filtrage RASL.
    let cra = make_hevc_nalu(HEVC_NAL_CRA_NUT, &[0x11, 0x22]);
    let out_cra = filter.filter_packet_to_annexb(&cfg, &cra, true).expect("CRA valide");
    assert!(out_cra.is_some(), "le CRA lui-même doit être décodé");

    // 2. RASL_N et RASL_R juste après le CRA : filtrés (None).
    let rasl_n = make_hevc_nalu(HEVC_NAL_RASL_N, &[0x33, 0x44]);
    assert!(
        filter.filter_packet_to_annexb(&cfg, &rasl_n, false).expect("RASL_N valide").is_none(),
        "RASL_N après CRA doit être filtré"
    );
    let mut aud_plus_rasl_r = make_hevc_nalu(35, &[0x10]); // AUD (non-VCL)
    aud_plus_rasl_r.extend_from_slice(&make_hevc_nalu(HEVC_NAL_RASL_R, &[0x55, 0x66]));
    assert!(
        filter.filter_packet_to_annexb(&cfg, &aud_plus_rasl_r, false).expect("AUD+RASL_R valide").is_none(),
        "AUD + RASL_R sans autre VCL après CRA doit être filtré"
    );

    // 3. RADL_R (leading décodable) : doit passer sans désarmer le filtrage des RASL suivants.
    let radl_r = make_hevc_nalu(HEVC_NAL_RADL_R, &[0x77, 0x88]);
    assert!(
        filter.filter_packet_to_annexb(&cfg, &radl_r, false).expect("RADL_R valide").is_some(),
        "RADL_R est décodable et doit passer"
    );

    // 4. TRAIL_R (trailing picture) : passe et ferme la fenêtre open-GOP (PassThrough).
    let trail = make_hevc_nalu(HEVC_NAL_TRAIL_R, &[0x99, 0xAA]);
    assert!(
        filter.filter_packet_to_annexb(&cfg, &trail, false).expect("TRAIL_R valide").is_some(),
        "TRAIL_R doit passer"
    );

    // 5. En lecture continue (sans nouvelle discontinuité), un CRA suivi d'un RASL passe.
    assert!(filter.filter_packet_to_annexb(&cfg, &cra, false).expect("CRA continu").is_some());
    assert!(
        filter.filter_packet_to_annexb(&cfg, &rasl_n, false).expect("RASL continu").is_some(),
        "en lecture continue, les références du CRA sont dans le DPB : RASL ne doit pas être filtré"
    );

    // 6. Nouvelle discontinuité (seek) : réarme le filtrage RASL.
    filter.on_discontinuity();
    assert!(filter.filter_packet_to_annexb(&cfg, &cra, true).expect("CRA post-seek").is_some());
    assert!(
        filter.filter_packet_to_annexb(&cfg, &rasl_n, false).expect("RASL post-seek").is_none(),
        "RASL post-seek doit de nouveau être filtré"
    );

    // 7. H.264 n'est jamais filtré.
    let h264_cfg = CodecConfig::parse(Codec::H264, &minimal_avcc()).expect("avcC valide");
    let h264_pkt = [0x00, 0x00, 0x00, 0x03, 0x65, 0x88, 0x84];
    let mut h264_filter = HevcOpenGopFilter::new();
    assert!(h264_filter.filter_packet_to_annexb(&h264_cfg, &h264_pkt, true).expect("H.264").is_some());
}

// --- CF2d.2-2 : arguments, confinement et poignées (sans GPU, actif en CI) ----------------------

#[test]
fn cf2d2_2_given_packet_ipc_args_when_parsed_then_validates_flags_and_rejects_conflict() {
    let args = parse_args(["--luid", "1a2b", "--packet-ipc"].into_iter().map(String::from)).expect("args valides");
    assert_eq!(args.luid, 0x1a2b);
    assert!(args.packet_ipc);
    assert!(!args.packet_channel);

    // Conflit --packet-channel et --packet-ipc refusé.
    assert!(parse_args(["--luid", "1a2b", "--packet-channel", "--packet-ipc"].into_iter().map(String::from)).is_err());

    // --hevc-store-dir relatif refusé.
    assert!(
        parse_args(["--luid", "1a2b", "--packet-ipc", "--hevc-store-dir", "rel\\path"].into_iter().map(String::from))
            .is_err()
    );
}

#[test]
fn cf2d2_2_given_invalid_pipe_handles_when_adopted_then_refused() {
    assert_eq!(take_handed_pipe(0).unwrap_err().code, ErrorCode::OpenFailed);
    assert_eq!(take_handed_pipe(u64::MAX).unwrap_err().code, ErrorCode::OpenFailed);
    assert_eq!(
        take_handed_pipe(std::io::stdin().as_raw_handle() as usize as u64).unwrap_err().code,
        ErrorCode::OpenFailed
    );
    assert_eq!(
        take_handed_pipe(std::io::stdout().as_raw_handle() as usize as u64).unwrap_err().code,
        ErrorCode::OpenFailed
    );

    // Une poignée de fichier disque (FILE_TYPE_DISK) doit être refusée par take_handed_pipe.
    let tmp = std::env::temp_dir().join(format!("ZZ-TEST-pipe-reject-{}.tmp", std::process::id()));
    let file = File::create(&tmp).expect("fichier temporaire");
    let raw = file.as_raw_handle() as usize as u64;
    let err = take_handed_pipe(raw).unwrap_err();
    drop(file);
    let _ = fs::remove_file(&tmp);
    assert_eq!(err.code, ErrorCode::OpenFailed);
}

struct StagedDecodeBin {
    exe: PathBuf,
    dir: PathBuf,
}

impl StagedDecodeBin {
    fn stage(label: &str) -> Self {
        Self::stage_in(&AppContainerProfile::DECODE, label)
    }

    fn stage_in(profile: &AppContainerProfile, label: &str) -> Self {
        ensure_appcontainer_profile(profile).expect("profil AppContainer");
        let ac_dir = profile_ac_dir(profile).expect("dossier AC");
        let dir = ac_dir.join(format!("ZZ-TEST-f2d2-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("creation dossier staging AC");
        let src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-decode"));
        let exe = dir.join("utsushi-decode.exe");
        fs::copy(&src, &exe).expect("copie utsushi-decode.exe dans dossier AC");
        Self { exe, dir }
    }
}

impl Drop for StagedDecodeBin {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn cf2d2_2_given_packet_ipc_outside_appcontainer_or_wrong_profile_when_spawned_then_refused_with_exit_3() {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-decode"));
    let out = Command::new(&exe).args(["--luid", "1", "--packet-ipc"]).output().expect("lancement hors AppContainer");
    assert_eq!(
        out.status.code(),
        Some(3),
        "confinement D10.2 : --packet-ipc hors AppContainer doit refuser avec code 3"
    );

    // Lancement dans le mauvais profil AppContainer (utsushi.analyze au lieu de utsushi.decode).
    let staged = StagedDecodeBin::stage_in(&AppContainerProfile::ANALYZE, "wrong-profile");
    let sup = Supervisor::new().expect("Supervisor");
    let mut wrong = sup
        .spawn(
            &ChildSpec {
                exe: staged.exe.clone(),
                args: vec!["--luid".into(), "1".into(), "--packet-ipc".into()],
                work_dir: None,
                confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
                policies: Policies::STRICT,
            },
            utsushi_ipc::Peer::Decode,
            Timeouts::default(),
        )
        .expect("lancement dans utsushi.analyze");
    let fail = next_failure(&mut wrong);
    assert!(
        matches!(fail, Failure::IncompatibleHandshake(Some(3)) | Failure::Exited(3)),
        "confinement D10.2 : --packet-ipc dans utsushi.analyze doit refuser avec code 3, eu {fail:?}"
    );
    wrong.stop();
}

#[test]
fn cf2d2_2_given_out_of_sequence_v3_commands_when_bridged_then_typed_error_and_clean_exit() {
    let cases: &[(&str, Message, ErrorCode)] = &[
        ("step_before_open", Message::Step { epoch: 1 }, ErrorCode::Internal),
        ("stats_before_open", Message::Stats { epoch: 1 }, ErrorCode::Internal),
        ("seek_before_open", Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 0 }, ErrorCode::Internal),
        ("rate_reserved", Message::Rate { epoch: 1, rate_permille: 1000 }, ErrorCode::NotSupported),
    ];

    for (label, bad_msg, expected_code) in cases {
        let mut ctrl_in = Vec::new();
        write_message(&mut ctrl_in, &Message::Hello { role: Role::Main }).expect("hello");
        write_message(&mut ctrl_in, bad_msg).expect("bad_msg");
        let mut ctrl_out = Vec::new();
        let res = run_bridge_with_channel(
            BridgeConfig { luid: 1, hevc_store_dir: None },
            None,
            Cursor::new(ctrl_in),
            &mut ctrl_out,
            Cursor::new(Vec::<u8>::new()),
            None::<Vec<u8>>,
        );
        assert!(res.is_err(), "{label} doit echouer");
        let mut r = Cursor::new(ctrl_out);
        assert_eq!(read_message(&mut r).expect("hello reply"), Some(Message::Hello { role: Role::Decode }));
        assert_eq!(
            read_message(&mut r).expect("error reply"),
            Some(Message::Error { code: *expected_code }),
            "code erreur attendu pour {label}"
        );
    }
}

// --- Helpers extraction MP4 synthétique -> paquets v1 (pour tests GPU #[ignore]) ----------------

struct ExtractedTrack {
    width: u32,
    height: u32,
    codec_private: Vec<u8>,
    samples: Vec<VideoPacket>,
}

fn find_box(data: &[u8], fourcc: &[u8; 4]) -> Option<(usize, usize)> {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let (hdr, size) = if size32 == 1 && pos + 16 <= data.len() {
            let s64 = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().ok()?) as usize;
            (16, s64)
        } else if size32 == 0 {
            (8, data.len() - pos)
        } else {
            (8, size32)
        };
        if size < hdr || pos + size > data.len() {
            return None;
        }
        if kind == fourcc {
            return Some((pos + hdr, pos + size));
        }
        pos += size;
    }
    None
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn generate_ffmpeg_mp4(codec: Codec, label: &str) -> TempFileGuard {
    let path = std::env::temp_dir().join(format!("ZZ-TEST-f2d2-{label}-{}.mp4", std::process::id()));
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
        "testsrc2=size=320x240:rate=30:duration=6",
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
                "open-gop=1:keyint=30:min-keyint=30:bframes=2:scenecut=0:log-level=error",
                "-tag:v",
                "hvc1",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        _ => unreachable!(),
    }
    cmd.args(["-f", "mp4"]).arg(&path);
    let status = cmd.status().expect("ffmpeg requis pour générer le flux synthétique F.2d.2");
    assert!(status.success(), "échec génération ffmpeg {label}");
    TempFileGuard(path)
}

fn packet_contains_hevc_nal(data: &[u8], nal_length_size: usize, target_nal_type: u8) -> bool {
    let mut pos = 0usize;
    while pos + nal_length_size <= data.len() {
        let nal_len = match nal_length_size {
            1 => usize::from(data[pos]),
            2 => usize::from(u16::from_be_bytes([data[pos], data[pos + 1]])),
            4 => u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize,
            _ => return false,
        };
        pos += nal_length_size;
        if pos + nal_len > data.len() {
            return false;
        }
        if nal_len >= 2 && hevc_nal_unit_type(&data[pos..pos + nal_len]) == Some(target_nal_type) {
            return true;
        }
        pos += nal_len;
    }
    false
}

fn extract_mp4_video_track(path: &PathBuf, codec: Codec, epoch: u32, require_ctts: bool) -> ExtractedTrack {
    let data = fs::read(path).expect("lecture mp4 synthétique");
    let (moov_s, moov_e) = find_box(&data, b"moov").expect("moov");
    let moov = &data[moov_s..moov_e];
    let (trak_s, trak_e) = find_box(moov, b"trak").expect("trak");
    let trak = &moov[trak_s..trak_e];
    let (mdia_s, mdia_e) = find_box(trak, b"mdia").expect("mdia");
    let mdia = &trak[mdia_s..mdia_e];
    let (mdhd_s, mdhd_e) = find_box(mdia, b"mdhd").expect("mdhd");
    let mdhd = &mdia[mdhd_s..mdhd_e];
    let timescale = if mdhd[0] == 1 {
        u32::from_be_bytes(mdhd[20..24].try_into().unwrap())
    } else {
        u32::from_be_bytes(mdhd[12..16].try_into().unwrap())
    };
    let (minf_s, minf_e) = find_box(mdia, b"minf").expect("minf");
    let minf = &mdia[minf_s..minf_e];
    let (stbl_s, stbl_e) = find_box(minf, b"stbl").expect("stbl");
    let stbl = &minf[stbl_s..stbl_e];

    // stsd -> avc1/hvc1 -> width, height, avcC/hvcC
    let (stsd_s, stsd_e) = find_box(stbl, b"stsd").expect("stsd");
    let stsd = &stbl[stsd_s..stsd_e];
    let entry = &stsd[8..];
    let entry_size = u32::from_be_bytes(entry[0..4].try_into().unwrap()) as usize;
    let entry = &entry[..entry_size];
    let width = u32::from(u16::from_be_bytes(entry[32..34].try_into().unwrap()));
    let height = u32::from(u16::from_be_bytes(entry[34..36].try_into().unwrap()));
    let cfg_tag = match codec {
        Codec::H264 => b"avcC",
        Codec::Hevc => b"hvcC",
        _ => unreachable!(),
    };
    let (cfg_s, cfg_e) = find_box(&entry[86..], cfg_tag).expect("avcC/hvcC");
    let codec_private = entry[86 + cfg_s..86 + cfg_e].to_vec();

    // stts
    let (stts_s, stts_e) = find_box(stbl, b"stts").expect("stts");
    let stts = &stbl[stts_s..stts_e];
    let stts_count = u32::from_be_bytes(stts[4..8].try_into().unwrap()) as usize;
    let mut deltas = Vec::new();
    for i in 0..stts_count {
        let o = 8 + i * 8;
        let cnt = u32::from_be_bytes(stts[o..o + 4].try_into().unwrap());
        let delta = u32::from_be_bytes(stts[o + 4..o + 8].try_into().unwrap());
        for _ in 0..cnt {
            deltas.push(u64::from(delta));
        }
    }

    // ctts (obligatoire pour les tests H.264 avec B-frames, optionnel pour les vidéos synthétiques MF)
    let mut cts_offsets: Vec<i64> = vec![0; deltas.len()];
    let ctts_box = if require_ctts {
        Some(find_box(stbl, b"ctts").expect("ctts obligatoire dans le test H.264 (B-frames)"))
    } else {
        find_box(stbl, b"ctts")
    };
    if let Some((ctts_s, ctts_e)) = ctts_box {
        let ctts = &stbl[ctts_s..ctts_e];
        let version = ctts[0];
        let count = u32::from_be_bytes(ctts[4..8].try_into().unwrap()) as usize;
        let mut idx = 0usize;
        for i in 0..count {
            let o = 8 + i * 8;
            let cnt = u32::from_be_bytes(ctts[o..o + 4].try_into().unwrap()) as usize;
            let raw = u32::from_be_bytes(ctts[o + 4..o + 8].try_into().unwrap());
            let off = if version == 0 { i64::from(raw) } else { i64::from(raw as i32) };
            for _ in 0..cnt {
                if idx < cts_offsets.len() {
                    cts_offsets[idx] = off;
                }
                idx += 1;
            }
        }
    }
    if require_ctts {
        assert!(cts_offsets.iter().any(|&o| o != 0), "ctts présent mais aucun décalage non nul (B-frames attendues)");
    }

    // stsz
    let (stsz_s, stsz_e) = find_box(stbl, b"stsz").expect("stsz");
    let stsz = &stbl[stsz_s..stsz_e];
    let default_size = u32::from_be_bytes(stsz[4..8].try_into().unwrap());
    let sample_count = u32::from_be_bytes(stsz[8..12].try_into().unwrap()) as usize;
    let mut sizes = Vec::with_capacity(sample_count);
    for i in 0..sample_count {
        if default_size != 0 {
            sizes.push(default_size as usize);
        } else {
            let o = 12 + i * 4;
            sizes.push(u32::from_be_bytes(stsz[o..o + 4].try_into().unwrap()) as usize);
        }
    }

    // stsc
    let (stsc_s, stsc_e) = find_box(stbl, b"stsc").expect("stsc");
    let stsc = &stbl[stsc_s..stsc_e];
    let stsc_count = u32::from_be_bytes(stsc[4..8].try_into().unwrap()) as usize;
    let mut stsc_entries = Vec::with_capacity(stsc_count);
    for i in 0..stsc_count {
        let o = 8 + i * 12;
        let first_chunk = u32::from_be_bytes(stsc[o..o + 4].try_into().unwrap()) as usize;
        let spc = u32::from_be_bytes(stsc[o + 4..o + 8].try_into().unwrap()) as usize;
        stsc_entries.push((first_chunk, spc));
    }

    // stco / co64
    let chunk_offsets: Vec<u64> = if let Some((s, e)) = find_box(stbl, b"stco") {
        let b = &stbl[s..e];
        let n = u32::from_be_bytes(b[4..8].try_into().unwrap()) as usize;
        (0..n).map(|i| u64::from(u32::from_be_bytes(b[8 + i * 4..12 + i * 4].try_into().unwrap()))).collect()
    } else {
        let (s, e) = find_box(stbl, b"co64").expect("co64");
        let b = &stbl[s..e];
        let n = u32::from_be_bytes(b[4..8].try_into().unwrap()) as usize;
        (0..n).map(|i| u64::from_be_bytes(b[8 + i * 8..16 + i * 8].try_into().unwrap())).collect()
    };

    // stss (keyframes, 1-based)
    let mut keyframes = vec![false; sample_count];
    if let Some((stss_s, stss_e)) = find_box(stbl, b"stss") {
        let stss = &stbl[stss_s..stss_e];
        let n = u32::from_be_bytes(stss[4..8].try_into().unwrap()) as usize;
        for i in 0..n {
            let idx = u32::from_be_bytes(stss[8 + i * 4..12 + i * 4].try_into().unwrap()) as usize;
            if idx >= 1 && idx <= sample_count {
                keyframes[idx - 1] = true;
            }
        }
    } else {
        keyframes.fill(true);
    }

    // Calcul des offsets par échantillon.
    let mut file = File::open(path).expect("reopen mp4");
    let mut samples = Vec::with_capacity(sample_count);
    let mut sample_idx = 0usize;
    let mut dts_ticks = 0u64;
    for (chunk_i, &chunk_off) in chunk_offsets.iter().enumerate() {
        let chunk_1 = chunk_i + 1;
        let spc = stsc_entries.iter().rev().find(|&&(first, _)| first <= chunk_1).map(|&(_, s)| s).unwrap_or(1);
        let mut off = chunk_off;
        for _ in 0..spc {
            if sample_idx >= sample_count {
                break;
            }
            let sz = sizes[sample_idx];
            let mut buf = vec![0u8; sz];
            file.seek(SeekFrom::Start(off)).expect("seek");
            file.read_exact(&mut buf).expect("read sample");
            off += sz as u64;
            let dts_us = ((dts_ticks as i128) * 1_000_000 / i128::from(timescale)) as i64;
            let pts_ticks = dts_ticks as i128 + i128::from(cts_offsets.get(sample_idx).copied().unwrap_or(0));
            let pts_us = (pts_ticks * 1_000_000 / i128::from(timescale)) as i64;
            samples.push(VideoPacket {
                epoch,
                pts_us,
                dts_us: Some(dts_us),
                is_keyframe: keyframes[sample_idx],
                discontinuity: sample_idx == 0,
                data: buf,
            });
            dts_ticks += deltas.get(sample_idx).copied().unwrap_or(1);
            sample_idx += 1;
        }
    }

    ExtractedTrack { width, height, codec_private, samples }
}

fn shared_supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("Supervisor"))
}

fn spawn_confined_bridge(staged: &StagedDecodeBin, luid: u64, hevc_store_dir: Option<&PathBuf>) -> Child {
    let sup = shared_supervisor();
    let mut args = vec!["--luid".into(), format!("{luid:x}"), "--packet-ipc".into()];
    if let Some(dir) = hevc_store_dir {
        args.push("--hevc-store-dir".into());
        args.push(dir.to_string_lossy().into_owned());
    }
    let mut child = sup
        .spawn(
            &ChildSpec {
                exe: staged.exe.clone(),
                args,
                work_dir: None,
                confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
                policies: Policies::STRICT,
            },
            utsushi_ipc::Peer::Decode,
            Timeouts::default(),
        )
        .expect("lancement utsushi-decode --packet-ipc confiné");
    let tok = child.inspect_token().expect("inspect_token");
    assert!(tok.is_app_container && tok.capability_count == 0 && tok.integrity_rid == 0x1000);
    assert!(child.matches_profile(&AppContainerProfile::DECODE).expect("matches_profile"));
    assert_eq!(next_message(&mut child), Message::Hello { role: Role::Decode });
    child
}

fn next_message(child: &mut Child) -> Message {
    let deadline = Instant::now() + WAIT;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "délai dépassé en attente d'un message du fils");
        if let Some(ev) = child.next_event(rem) {
            match ev {
                Event::Message(m) => return m,
                Event::Failed(f) => panic!("échec inattendu du fils : {f:?}"),
            }
        }
    }
}

fn next_failure(child: &mut Child) -> Failure {
    let deadline = Instant::now() + WAIT;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "délai dépassé en attente d'un échec du fils");
        if let Some(ev) = child.next_event(rem) {
            match ev {
                Event::Failed(f) => return f,
                Event::Message(m) => panic!("message inattendu au lieu d'un échec : {m:?}"),
            }
        }
    }
}

// --- CF2d.2-1 : pont H.264 confiné (GPU réel, #[ignore]) ----------------------------------------

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_1_given_h264_packet_stream_when_bridged_in_confined_decode_then_pool_seek_step_stats_ok() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    // Vidéo synthétique H.264 de 6 secondes avec vraies B-frames (ctts obligatoire, PTS != DTS).
    let mp4 = generate_ffmpeg_mp4(Codec::H264, "h264-bframes");
    let track = extract_mp4_video_track(&mp4.0, Codec::H264, 1, true);
    assert!(track.samples.len() >= 150);
    assert!(
        track.samples.iter().any(|p| p.dts_us.is_some_and(|d| d != p.pts_us)),
        "le flux H.264 doit contenir des B-frames (PTS != DTS)"
    );

    let staged = StagedDecodeBin::stage("h264-bridge");
    // Pré-chauffage du superviseur et du threadpool RPC AppContainer avant le relevé de poignées.
    {
        let mut warmup = spawn_confined_bridge(&staged, luid, None);
        warmup.stop();
        thread::sleep(Duration::from_millis(50));
    }
    let handles_before = current_handle_count();

    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        // Producteur de paquets v1 dans un thread dédié :
        // - Époque 1 : 20 premières images, puis 20 suivantes sur signal 1 pour Step 2
        // - Époque 2 (Seek Precise à 5 s) : depuis la keyframe <= 5 s jusqu'à la fin
        // - Époque 3 (Seek Keyframe à 2 s) : depuis la keyframe <= 2 s jusqu'à Eos
        let (sig_tx, sig_rx) = std::sync::mpsc::channel::<u32>();
        let track_clone_priv = track.codec_private.clone();
        let samples = track.samples.clone();
        let (w, h) = (track.width, track.height);
        let producer = thread::spawn(move || {
            write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
            let make_init = |epoch| {
                PacketMessage::StreamInit(StreamInit {
                    epoch,
                    codec: Codec::H264,
                    width: w,
                    height: h,
                    matrix: ColorMatrix::Bt709,
                    full_range: false,
                    sar: None,
                    rotation: Rotation::Deg0,
                    codec_private: track_clone_priv.clone(),
                })
            };
            // Époque 1 : envoie 20 paquets initiaux puis 20 paquets pour Step 2 (déterministe, sans course).
            write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
            for pkt in samples.iter().take(20) {
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
            }
            pipe_writer.flush().unwrap();

            assert_eq!(sig_rx.recv().unwrap(), 1);
            for pkt in samples.iter().skip(20).take(20) {
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
            }
            pipe_writer.flush().unwrap();

            // Attend signal pour époque 2 (Seek Precise à 5 s)
            assert_eq!(sig_rx.recv().unwrap(), 2);
            write_packet_message(&mut pipe_writer, &make_init(2)).unwrap();
            let kf_5s = samples.iter().rposition(|p| p.is_keyframe && p.pts_us <= 5_000_000).unwrap_or(0);
            for (i, pkt) in samples[kf_5s..].iter().enumerate() {
                if i % 8 == 0 {
                    thread::sleep(Duration::from_millis(5));
                }
                let mut p = pkt.clone();
                p.epoch = 2;
                p.discontinuity = i == 0;
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(p)).unwrap();
            }
            write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 2 }).unwrap();
            pipe_writer.flush().unwrap();

            // Attend signal pour époque 3 (Seek Keyframe à 2 s)
            assert_eq!(sig_rx.recv().unwrap(), 3);
            write_packet_message(&mut pipe_writer, &make_init(3)).unwrap();
            let kf_2s = samples.iter().rposition(|p| p.is_keyframe && p.pts_us <= 2_000_000).unwrap_or(0);
            for (i, pkt) in samples[kf_2s..].iter().take(15).enumerate() {
                let mut p = pkt.clone();
                p.epoch = 3;
                p.discontinuity = i == 0;
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(p)).unwrap();
            }
            write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 3 }).unwrap();
            pipe_writer.flush().unwrap();
        });

        // 1. PoolInit NV12 valide
        let pool_init = match next_message(&mut child) {
            Message::PoolInit(p) => p,
            other => panic!("PoolInit attendu, reçu {other:?}"),
        };
        assert_eq!(pool_init.epoch, 1);
        assert_eq!(pool_init.pixel_format, PixelFormat::Nv12);
        assert_eq!(pool_init.width, track.width);
        assert_eq!(pool_init.height, track.height);
        assert_eq!(pool_init.handles.len(), 5);
        // Preuve d'import réel des poignées partagées GPU (texture NV12 + fence) depuis le fils confiné.
        let imported_tex = child.import_handle(pool_init.handles[0], commun::TEXTURE_ACCESS).expect("import texture");
        let imported_fence = child.import_handle(pool_init.fence, commun::FENCE_ACCESS).expect("import fence");
        drop(imported_tex);
        drop(imported_fence);

        // 2. Première image + FrameRelease
        let (slot, fence_val, pts1) = match next_message(&mut child) {
            Message::FrameReady { epoch: 1, slot, fence_val, pts_us } => (slot, fence_val, pts_us),
            other => panic!("FrameReady attendu, reçu {other:?}"),
        };
        child.fence_signaled(fence_val);
        child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");

        // 3. Stats -> video_bitrate_bps == 0 (C75)
        child.send(Message::Stats { epoch: 1 }).expect("Stats");
        let mut got_stats = false;
        while !got_stats {
            match next_message(&mut child) {
                Message::StatsReply { epoch: 1, video_bitrate_bps, .. } => {
                    assert_eq!(video_bitrate_bps, 0, "C75 : débit inconnu sur MKV/MOV = 0");
                    got_stats = true;
                }
                Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                }
                other => panic!("StatsReply ou FrameReady attendu, reçu {other:?}"),
            }
        }

        // 4. Step : bascule en mode image par image, draine ce qui était déjà en transit dans le tube,
        // puis vérifie qu'un second Step produit exactement UNE image et s'arrête.
        child.send(Message::Step { epoch: 1 }).expect("Step 1");
        let mut last_step_pts = pts1;
        while let Some(ev) = child.next_event(Duration::from_millis(120)) {
            match ev {
                Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, pts_us }) => {
                    assert!(pts_us >= last_step_pts);
                    last_step_pts = pts_us;
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                }
                other => panic!("FrameReady en transit attendu, reçu {other:?}"),
            }
        }
        sig_tx.send(1).unwrap();
        child.send(Message::Step { epoch: 1 }).expect("Step 2");
        let step_pts = match next_message(&mut child) {
            Message::FrameReady { epoch: 1, slot, fence_val, pts_us } => {
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                pts_us
            }
            other => panic!("FrameReady après Step 2 attendu, reçu {other:?}"),
        };
        assert!(step_pts >= last_step_pts);
        assert!(child.next_event(Duration::from_millis(150)).is_none(), "après Step, le décodeur doit s'arrêter");

        // 5. Seek Precise à 5 s (époque 2)
        child.seek(2, SeekMode::Precise, 5_000_000).expect("Seek Precise 5s");
        sig_tx.send(2).unwrap();
        let first_pts_e2 = match next_message(&mut child) {
            Message::FrameReady { epoch: 2, slot, fence_val, pts_us } => {
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 2, slot, fence_val }).expect("FrameRelease");
                pts_us
            }
            other => panic!("FrameReady époque 2 attendu, reçu {other:?}"),
        };
        assert!(first_pts_e2 >= 5_000_000, "C3 : Seek Precise à 5 s doit livrer pts >= 5 s, eu {first_pts_e2}");
        // Lire jusqu'à Eos époque 2
        let mut last_pts = first_pts_e2;
        loop {
            match next_message(&mut child) {
                Message::FrameReady { epoch: 2, slot, fence_val, pts_us } => {
                    assert!(pts_us >= last_pts, "monotonie PTS");
                    last_pts = pts_us;
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 2, slot, fence_val }).expect("FrameRelease");
                }
                Message::Eos { epoch: 2 } => break,
                other => panic!("FrameReady ou Eos époque 2 attendu, reçu {other:?}"),
            }
        }

        // 6. Step après Eos : sans effet ni erreur (C67) ; Stats après Eos : 0
        child.send(Message::Step { epoch: 2 }).expect("Step après Eos");
        child.send(Message::Stats { epoch: 2 }).expect("Stats après Eos");
        assert_eq!(
            next_message(&mut child),
            Message::StatsReply { epoch: 2, video_bitrate_bps: 0, audio_bitrate_bps: 0 }
        );

        // 7. Seek Keyframe à 2 s (époque 3)
        child.seek(3, SeekMode::Keyframe, 2_000_000).expect("Seek Keyframe 2s");
        sig_tx.send(3).unwrap();
        let mut frames_e3 = 0usize;
        loop {
            match next_message(&mut child) {
                Message::FrameReady { epoch: 3, slot, fence_val, .. } => {
                    frames_e3 += 1;
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 3, slot, fence_val }).expect("FrameRelease");
                }
                Message::Eos { epoch: 3 } => break,
                other => panic!("FrameReady ou Eos époque 3 attendu, reçu {other:?}"),
            }
        }
        assert!(frames_e3 > 0, "Seek Keyframe doit produire des images");

        producer.join().expect("producer join");
        child.stop();
    }

    // 0 fuite de poignée côté principal (tolérance 0 après fermeture).
    thread::sleep(Duration::from_millis(50));
    let handles_after = current_handle_count();
    assert!(
        handles_after <= handles_before,
        "fuite de poignées côté principal : avant={handles_before}, après={handles_after}"
    );
}

// --- CF2d.2-1 : pont HEVC open-GOP (CRA + RASL) confiné (GPU réel, #[ignore]) -------------------

#[test]
#[ignore = "GPU D3D11 + extension HEVC requis ; lancer en local"]
fn cf2d2_1_given_hevc_open_gop_cra_rasl_stream_when_bridged_in_confined_decode_then_rasl_filtered() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let hevc_pkg = ALLOWED_HEVC_APPX_FAMILIES.iter().find_map(|fam| query_verified_appx_package(fam));
    let Some(hevc_pkg) = hevc_pkg else {
        eprintln!("extension HEVC absente sur ce poste : test HEVC open-GOP ignoré");
        return;
    };

    let mp4 = generate_ffmpeg_mp4(Codec::Hevc, "hevc-open-gop");
    let track = extract_mp4_video_track(&mp4.0, Codec::Hevc, 1, false);
    let hevc_cfg = CodecConfig::parse(Codec::Hevc, &track.codec_private).expect("hvcC");
    let cra_5s = track
        .samples
        .iter()
        .rposition(|p| {
            p.pts_us <= 5_000_000 && packet_contains_hevc_nal(&p.data, hevc_cfg.nal_length_size, HEVC_NAL_CRA_NUT)
        })
        .expect("le flux HEVC open-GOP doit contenir un CRA (NAL 21) à <= 5 s");
    assert!(
        packet_contains_hevc_nal(&track.samples[cra_5s].data, hevc_cfg.nal_length_size, HEVC_NAL_CRA_NUT),
        "l'image clé sélectionnée pour le seek HEVC doit être un CRA (NAL 21)"
    );

    let staged = StagedDecodeBin::stage("hevc-open-gop");
    // Pré-chauffage du superviseur et du threadpool RPC AppContainer avant le relevé de poignées.
    {
        let mut warmup = spawn_confined_bridge(&staged, luid, Some(&hevc_pkg.install_dir));
        warmup.stop();
        thread::sleep(Duration::from_millis(50));
    }
    let handles_before = current_handle_count();

    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 HEVC");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, Some(&hevc_pkg.install_dir));
        child.open(&pipe_read_file, 1, 0).expect("Open HEVC");
        drop(pipe_read_file);

        let (sig_tx, sig_rx) = std::sync::mpsc::channel::<u32>();
        let priv_bytes = track.codec_private.clone();
        let samples = track.samples.clone();
        let (w, h) = (track.width, track.height);
        let producer = thread::spawn(move || {
            write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
            let make_init = |epoch| {
                PacketMessage::StreamInit(StreamInit {
                    epoch,
                    codec: Codec::Hevc,
                    width: w,
                    height: h,
                    matrix: ColorMatrix::Bt709,
                    full_range: false,
                    sar: None,
                    rotation: Rotation::Deg0,
                    codec_private: priv_bytes.clone(),
                })
            };

            // Époque 1 : lecture initiale
            write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
            for pkt in samples.iter().take(20) {
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
            }
            pipe_writer.flush().unwrap();

            // Époque 2 : Seek Precise à 5 s sur un vrai CRA (NAL 21) suivi de trames RASL_N / RASL_R
            // (filtrées avant la MFT par HevcOpenGopFilter sans inversion PTS ni faux CorruptMedia).
            assert_eq!(sig_rx.recv().unwrap(), 2);
            write_packet_message(&mut pipe_writer, &make_init(2)).unwrap();
            let mut first = samples[cra_5s].clone();
            first.epoch = 2;
            first.is_keyframe = true;
            first.discontinuity = true;
            let kf_pts = first.pts_us;
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(first)).unwrap();

            // Deux trames RASL (NAL 8 et 9) à PTS antérieurs à `kf_pts` juste après le CRA.
            for (nal_t, dt) in [(HEVC_NAL_RASL_N, -66_666i64), (HEVC_NAL_RASL_R, -33_333i64)] {
                write_packet_message(
                    &mut pipe_writer,
                    &PacketMessage::VideoPacket(VideoPacket {
                        epoch: 2,
                        pts_us: (kf_pts + dt).max(0),
                        dts_us: Some(kf_pts),
                        is_keyframe: false,
                        discontinuity: false,
                        data: make_hevc_nalu(nal_t, &[0xDE, 0xAD, 0xBE, 0xEF]),
                    }),
                )
                .unwrap();
            }

            // Suite du flux jusqu'à Eos (rythmé pour rester sous MAX_PACKET_QUEUE_ITEMS = 64 sans canal crédit)
            for (i, pkt) in samples[cra_5s + 1..].iter().enumerate() {
                if i % 8 == 0 {
                    thread::sleep(Duration::from_millis(5));
                }
                let mut p = pkt.clone();
                p.epoch = 2;
                p.discontinuity = false;
                write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(p)).unwrap();
            }
            write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 2 }).unwrap();
            pipe_writer.flush().unwrap();
        });

        let pool_init = match next_message(&mut child) {
            Message::PoolInit(p) => p,
            other => panic!("PoolInit HEVC attendu, reçu {other:?}"),
        };
        assert_eq!(pool_init.pixel_format, PixelFormat::Nv12);

        // Consomme une image en époque 1
        match next_message(&mut child) {
            Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
            }
            other => panic!("FrameReady époque 1 attendu, reçu {other:?}"),
        }

        // Seek Precise 5 s (époque 2) avec CRA + RASL
        child.seek(2, SeekMode::Precise, 5_000_000).expect("Seek HEVC 5s");
        sig_tx.send(2).unwrap();
        let mut last_pts = None;
        let mut count_e2 = 0usize;
        loop {
            match next_message(&mut child) {
                Message::FrameReady { epoch: 2, slot, fence_val, pts_us } => {
                    assert!(pts_us >= 5_000_000, "C3 : pts >= 5 s attendu, eu {pts_us}");
                    if let Some(prev) = last_pts {
                        assert!(pts_us >= prev, "0 inversion PTS : {pts_us} < {prev}");
                    }
                    last_pts = Some(pts_us);
                    count_e2 += 1;
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 2, slot, fence_val }).expect("FrameRelease");
                }
                Message::Eos { epoch: 2 } => break,
                other => panic!("FrameReady ou Eos HEVC époque 2 attendu, reçu {other:?}"),
            }
        }
        assert!(count_e2 > 0, "au moins une image HEVC >= 5 s doit être livrée");

        producer.join().expect("producer join");
        child.stop();
    }

    thread::sleep(Duration::from_millis(50));
    let handles_after = current_handle_count();
    assert!(
        handles_after <= handles_before,
        "fuite de poignées HEVC côté principal : avant={handles_before}, après={handles_after}"
    );
}

// --- CF2d.2-1 : émission de Credit v1 sur le canal retour (GPU réel, #[ignore]) -----------------

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_1_given_bridge_with_credit_pipe_when_streaming_then_emits_valid_v1_credits() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
    let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
    let (pkt_r, mut pkt_w) = std::io::pipe().expect("pkt pipe");
    let (mut cred_r, cred_w) = std::io::pipe().expect("credit pipe");

    let bridge = thread::spawn(move || {
        run_bridge_with_channel(
            BridgeConfig { luid, hevc_store_dir: None },
            None,
            ctrl_r,
            &mut reply_w,
            pkt_r,
            Some(cred_w),
        )
    });

    // Poignée de main v3 + Open
    write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
    assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
    write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

    // Flux paquets v1
    write_packet_message(&mut pkt_w, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
    write_packet_message(
        &mut pkt_w,
        &PacketMessage::StreamInit(StreamInit {
            epoch: 1,
            codec: Codec::H264,
            width: track.width,
            height: track.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: track.codec_private.clone(),
        }),
    )
    .unwrap();
    for pkt in &track.samples {
        write_packet_message(&mut pkt_w, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
    }
    write_packet_message(&mut pkt_w, &PacketMessage::Eos { epoch: 1 }).unwrap();
    drop(pkt_w);

    // Lecture v3 jusqu'à Eos
    let mut got_pool = false;
    loop {
        match read_message(&mut reply_r).unwrap().expect("msg v3") {
            Message::PoolInit(_) => got_pool = true,
            Message::FrameReady { epoch, slot, fence_val, .. } => {
                write_message(&mut ctrl_w, &Message::FrameRelease { epoch, slot, fence_val }).unwrap();
            }
            Message::Eos { epoch: 1 } => break,
            other => panic!("message inattendu : {other:?}"),
        }
    }
    assert!(got_pool);
    drop(ctrl_w);
    let _ = bridge.join().expect("bridge thread");

    // Vérification du canal retour v1 : Hello(Decode) puis Credit valides.
    assert_eq!(read_packet_message(&mut cred_r).unwrap(), Some(PacketMessage::Hello { role: Role::Decode }));
    let mut credit_count = 0usize;
    while let Some(msg) = read_packet_message(&mut cred_r).unwrap() {
        match msg {
            PacketMessage::Credit { epoch: 1, packets: 1, bytes } => {
                assert!(bytes > 0);
                credit_count += 1;
            }
            other => panic!("Credit attendu, reçu {other:?}"),
        }
    }
    assert!(credit_count >= track.samples.len(), "chaque paquet consommé doit rendre son crédit");
}

// --- CF2d.2-2 : canal v1 hostile en processus confiné (GPU réel, #[ignore]) ---------------------

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_hostile_v1_frames_in_confined_bridge_then_rejected_with_zero_handle_leak() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let staged = StagedDecodeBin::stage("hostile-v1");
    let _ = shared_supervisor();
    let handles_before = current_handle_count();

    // Cas 1 : version de canal v1 != 1 (v2) -> erreur typée et arrêt propre.
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe hostile v2");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        let mut bad_ver = Vec::new();
        bad_ver.extend_from_slice(&8u32.to_le_bytes());
        bad_ver.push(PacketKind::Hello as u8);
        bad_ver.extend_from_slice(&PACKET_MAGIC);
        bad_ver.extend_from_slice(&2u16.to_le_bytes());
        bad_ver.push(Role::Analyze as u8);
        pipe_writer.write_all(&bad_ver).unwrap();
        pipe_writer.flush().unwrap();
        drop(pipe_writer);

        let fail = next_failure(&mut child);
        assert!(matches!(fail, Failure::Reported(_)), "erreur fils attendue sur v2, eu {fail:?}");
        child.stop();
    }

    // Cas 2 : longueur NALU dépassant le paquet après StreamInit -> CorruptMedia.
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe hostile nalu");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: 320,
                height: 240,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: minimal_avcc(),
            }),
        )
        .unwrap();
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::VideoPacket(VideoPacket {
                epoch: 1,
                pts_us: 0,
                dts_us: Some(0),
                is_keyframe: true,
                discontinuity: true,
                // Préfixe NALU annonçant 1024 octets dans un paquet de 8 octets.
                data: vec![0x00, 0x00, 0x04, 0x00, 0x65, 0x01, 0x02, 0x03],
            }),
        )
        .unwrap();
        pipe_writer.flush().unwrap();
        drop(pipe_writer);

        // Peut recevoir PoolInit puis Failure::ChildError(CorruptMedia).
        let deadline = Instant::now() + WAIT;
        let mut got_corrupt = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_secs(5)) {
                match ev {
                    Event::Message(Message::PoolInit(_)) => {}
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_corrupt = true;
                        break;
                    }
                    other => panic!("PoolInit ou ChildError(CorruptMedia) attendu, reçu {other:?}"),
                }
            }
        }
        assert!(got_corrupt, "préfixe NALU invalide doit produire ChildError(CorruptMedia)");
        child.stop();
    }

    // Cas 3 : --hevc-store-dir pointant hors WindowsApps sur un flux HEVC -> refusé sans chargement hors WindowsApps.
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe hostile hevc dir");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let fake_dir = PathBuf::from(r"C:\Windows\Temp");
        let mut child = spawn_confined_bridge(&staged, luid, Some(&fake_dir));
        child.open(&pipe_read_file, 1, 0).expect("Open HEVC fake dir");
        drop(pipe_read_file);

        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Hevc,
                width: 320,
                height: 240,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: minimal_hvcc(),
            }),
        )
        .unwrap();
        pipe_writer.flush().unwrap();
        drop(pipe_writer);

        let fail = next_failure(&mut child);
        assert!(
            matches!(
                fail,
                Failure::Reported(
                    ErrorCode::SystemExtensionMissing | ErrorCode::DecoderFailed | ErrorCode::UnsupportedProfile
                )
            ),
            "--hevc-store-dir hors WindowsApps doit échouer proprement, eu {fail:?}"
        );
        child.stop();
    }

    // Laisse les threads lecteurs de `Child` relâcher leurs poignées de tubes avant le relevé.
    thread::sleep(Duration::from_millis(50));
    let handles_after = current_handle_count();
    assert!(
        handles_after <= handles_before,
        "fuite de poignées sur canal hostile : avant={handles_before}, après={handles_after}"
    );
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_1_given_confined_packet_ipc_in_step_pause_when_queue_saturates_then_immediate_limit_exceeded() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    let staged = StagedDecodeBin::stage("step-saturation");
    let _ = shared_supervisor();

    let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 saturation");
    let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
    let mut child = spawn_confined_bridge(&staged, luid, None);
    child.open(&pipe_read_file, 1, 0).expect("Open");
    drop(pipe_read_file);

    let (flood_tx, flood_rx) = std::sync::mpsc::channel::<()>();
    let priv_bytes = track.codec_private.clone();
    let samples = track.samples.clone();
    let (w, h) = (track.width, track.height);
    let producer = thread::spawn(move || {
        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: priv_bytes,
            }),
        )
        .unwrap();
        // Envoie assez de paquets pour remplir la latence MFT et obtenir PoolInit + 1 image.
        for pkt in samples.iter().take(20) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        // Attend que le principal passe en Step (budget = 0, lecture suspendue), puis sature la file.
        if flood_rx.recv().is_err() {
            return;
        }
        let template = samples[0].clone();
        for i in 0..(MAX_PACKET_QUEUE_ITEMS + 16) {
            let mut pkt = template.clone();
            pkt.pts_us = (i as i64 + 10) * 33_333;
            pkt.dts_us = Some(pkt.pts_us);
            pkt.is_keyframe = false;
            pkt.discontinuity = false;
            if write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt)).is_err() {
                break;
            }
        }
        let _ = pipe_writer.flush();
    });

    match next_message(&mut child) {
        Message::PoolInit(_) => {}
        other => panic!("PoolInit attendu, reçu {other:?}"),
    }

    // Passe en mode Step : consomme 1 image puis budget = Some(0) (lecture suspendue).
    child.send(Message::Step { epoch: 1 }).expect("Step");
    match next_message(&mut child) {
        Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
            child.fence_signaled(fence_val);
            child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
        }
        other => panic!("FrameReady attendu après Step, reçu {other:?}"),
    }

    // Sature la file pendant la pause Step : erreur LimitExceeded attendue immédiatement (< 3 s).
    flood_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_limit = false;
    while Instant::now() < deadline {
        if let Some(ev) = child.next_event(Duration::from_millis(200)) {
            match ev {
                Event::Failed(Failure::Reported(ErrorCode::LimitExceeded)) => {
                    got_limit = true;
                    break;
                }
                Event::Message(Message::FrameReady { .. }) => {
                    // Une image déjà en vol avant le Step peut arriver ; on continue jusqu'à la faute.
                }
                other => panic!("Failure::Reported(LimitExceeded) attendu, reçu {other:?}"),
            }
        }
    }
    assert!(got_limit, "saturation pendant Step doit produire immédiatement ErrorCode::LimitExceeded");
    child.stop();
    let _ = producer.join();
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_1_given_stream_init_before_seek_v3_when_bridged_then_buffered_and_resumes_cleanly() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 180);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    let staged = StagedDecodeBin::stage("stream-init-before-seek");
    let _ = shared_supervisor();

    let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 order");
    let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
    let mut child = spawn_confined_bridge(&staged, luid, None);
    child.open(&pipe_read_file, 1, 0).expect("Open");
    drop(pipe_read_file);

    let (send_e2_tx, send_e2_rx) = std::sync::mpsc::channel::<()>();
    let (e2_sent_tx, e2_sent_rx) = std::sync::mpsc::channel::<()>();
    let priv_bytes = track.codec_private.clone();
    let samples = track.samples.clone();
    let (w, h) = (track.width, track.height);
    let producer = thread::spawn(move || {
        let make_init = |epoch| {
            PacketMessage::StreamInit(StreamInit {
                epoch,
                codec: Codec::H264,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: priv_bytes.clone(),
            })
        };
        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
        for pkt in samples.iter().take(20) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        // Attend que l'époque 1 ait consommé et libéré ses images, puis envoie StreamInit(2) AVANT Seek(2) v3.
        send_e2_rx.recv().unwrap();
        write_packet_message(&mut pipe_writer, &make_init(2)).unwrap();
        pipe_writer.flush().unwrap();
        e2_sent_tx.send(()).unwrap();

        // Attend que Seek(2) soit émis, puis envoie les paquets époque 2 jusqu'à Eos.
        send_e2_rx.recv().unwrap();
        let kf_5s = samples.iter().rposition(|p| p.is_keyframe && p.pts_us <= 5_000_000).unwrap_or(0);
        for (i, pkt) in samples[kf_5s..].iter().enumerate() {
            if i % 8 == 0 {
                thread::sleep(Duration::from_millis(5));
            }
            let mut p = pkt.clone();
            p.epoch = 2;
            p.discontinuity = i == 0;
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(p)).unwrap();
        }
        write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 2 }).unwrap();
        pipe_writer.flush().unwrap();
    });

    match next_message(&mut child) {
        Message::PoolInit(_) => {}
        other => panic!("PoolInit attendu, reçu {other:?}"),
    }
    // Consomme et libère toutes les images prêtes en époque 1 pour que can_pull_packet() soit vrai.
    let mut got_e1 = false;
    loop {
        match child.next_event(Duration::from_millis(100)) {
            Some(Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. })) => {
                got_e1 = true;
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
            }
            None if got_e1 => break,
            None => continue,
            Some(other) => panic!("FrameReady époque 1 attendu, reçu {other:?}"),
        }
    }

    // Impose l'arrivée de StreamInit(2) sur v1 AVANT l'envoi de Seek(2) sur v3.
    send_e2_tx.send(()).unwrap();
    e2_sent_rx.recv().unwrap();
    thread::sleep(Duration::from_millis(150));

    child.seek(2, SeekMode::Precise, 5_000_000).expect("Seek 2");
    send_e2_tx.send(()).unwrap();
    let mut got_frame_e2 = false;
    loop {
        match next_message(&mut child) {
            Message::FrameReady { epoch: 2, slot, fence_val, pts_us } => {
                assert!(pts_us >= 5_000_000, "pts >= 5 s attendu, eu {pts_us}");
                got_frame_e2 = true;
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 2, slot, fence_val }).expect("FrameRelease");
            }
            Message::Eos { epoch: 2 } => break,
            other => panic!("FrameReady ou Eos époque 2 attendu, reçu {other:?}"),
        }
    }
    assert!(got_frame_e2, "au moins une image époque 2 doit être livrée après StreamInit avant Seek");
    child.stop();
    producer.join().expect("producer join");
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_hostile_future_epoch_without_seek_when_bridged_then_corrupt_media() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    let staged = StagedDecodeBin::stage("hostile-future-epoch");
    let _ = shared_supervisor();

    let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 future epoch");
    let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
    let mut child = spawn_confined_bridge(&staged, luid, None);
    child.open(&pipe_read_file, 1, 0).expect("Open");
    drop(pipe_read_file);

    let (send_tx, send_rx) = std::sync::mpsc::channel::<()>();
    let priv_bytes = track.codec_private.clone();
    let samples = track.samples.clone();
    let (w, h) = (track.width, track.height);
    let producer = thread::spawn(move || {
        let make_init = |epoch| {
            PacketMessage::StreamInit(StreamInit {
                epoch,
                codec: Codec::H264,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: priv_bytes.clone(),
            })
        };
        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
        for pkt in samples.iter().take(20) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        // Envoie StreamInit(99) alors qu'aucun Seek(99) ne viendra jamais, et garde le tube ouvert.
        send_rx.recv().unwrap();
        let _ = write_packet_message(&mut pipe_writer, &make_init(99));
        let _ = pipe_writer.flush();
        let _ = send_rx.recv();
    });

    match next_message(&mut child) {
        Message::PoolInit(_) => {}
        other => panic!("PoolInit attendu, reçu {other:?}"),
    }
    match next_message(&mut child) {
        Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
            child.fence_signaled(fence_val);
            child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
        }
        other => panic!("FrameReady époque 1 attendu, reçu {other:?}"),
    }

    send_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got_corrupt = false;
    while Instant::now() < deadline {
        if let Some(ev) = child.next_event(Duration::from_millis(250)) {
            match ev {
                Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                    got_corrupt = true;
                    break;
                }
                Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. }) => {
                    child.fence_signaled(fence_val);
                    let _ = child.send(Message::FrameRelease { epoch: 1, slot, fence_val });
                }
                other => panic!("Failure::Reported(CorruptMedia) attendu, reçu {other:?}"),
            }
        }
    }
    assert!(got_corrupt, "une époque future sans Seek correspondant doit échouer en CorruptMedia");
    child.stop();
    drop(send_tx);
    let _ = producer.join();
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_wrong_fence_val_in_frame_release_when_bridged_then_rejected() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    // Cas 1 : FrameRelease avec mauvaise fence_val -> Error(Internal).
    // Cas 2 : FrameRelease sur un slot non tenu -> Error(Internal).
    for wrong_slot in [false, true] {
        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
        let (pkt_r, mut pkt_w) = std::io::pipe().expect("pkt pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                pkt_r,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

        write_packet_message(&mut pkt_w, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pkt_w,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: track.width,
                height: track.height,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: track.codec_private.clone(),
            }),
        )
        .unwrap();
        for pkt in track.samples.iter().take(20) {
            write_packet_message(&mut pkt_w, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        let _ = pkt_w.flush();

        assert!(matches!(read_message(&mut reply_r).unwrap(), Some(Message::PoolInit(_))));
        let (slot, fence_val) = match read_message(&mut reply_r).unwrap() {
            Some(Message::FrameReady { epoch: 1, slot, fence_val, .. }) => (slot, fence_val),
            other => panic!("FrameReady attendu, reçu {other:?}"),
        };

        let bad_release = if wrong_slot {
            Message::FrameRelease { epoch: 1, slot: (slot + 1) % 5, fence_val }
        } else {
            Message::FrameRelease { epoch: 1, slot, fence_val: fence_val.saturating_add(999) }
        };
        write_message(&mut ctrl_w, &bad_release).unwrap();
        let _ = ctrl_w.flush();
        drop(ctrl_w);

        // Peut recevoir des FrameReady déjà en vol avant l'erreur, mais doit finir en Error(Internal).
        let mut got_internal_err = false;
        while let Ok(Some(msg)) = read_message(&mut reply_r) {
            match msg {
                Message::FrameReady { .. } => {}
                Message::Error { code: ErrorCode::Internal } => {
                    got_internal_err = true;
                    break;
                }
                other => panic!("Error(Internal) attendu sur mauvais FrameRelease, reçu {other:?}"),
            }
        }
        drop(pkt_w);
        let res = bridge.join().expect("bridge join");
        assert!(
            got_internal_err && res.is_err(),
            "FrameRelease invalide (wrong_slot={wrong_slot}) doit être refusé avec Error(Internal)"
        );
    }
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_silent_v1_producer_in_confined_packet_ipc_when_awaiting_packets_then_closes_with_error_in_bounded_time()
 {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let staged = StagedDecodeBin::stage("silent-v1-producer");

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

    // Cas 1 : le producteur envoie Hello + StreamInit + 5 trames puis reste muet (attente de crédit)
    // sans remplir la file ni fermer le tube. Le pont doit clore en erreur dans un délai borné (< 10 s,
    // bien avant le watchdog NoFrame de 20 s du principal) et fermer le tube côté producteur.
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 silent mid-stream");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        let priv_bytes = track.codec_private.clone();
        let samples = track.samples.clone();
        let (w, h) = (track.width, track.height);
        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pipe_writer,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: w,
                height: h,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: priv_bytes,
            }),
        )
        .unwrap();
        for pkt in samples.iter().take(10) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        match next_message(&mut child) {
            Message::PoolInit(_) => {}
            other => panic!("PoolInit attendu, reçu {other:?}"),
        }

        // Consomme les trames produites et libère chaque slot ; le pont attend alors la suite sur v1.
        // Couvre `PACKET_INIT_IDLE_TIMEOUT` (12 s, > budget probe 10 s et < NoFrame 20 s).
        let deadline = Instant::now() + Duration::from_secs(16);
        let mut got_reported_err = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_millis(250)) {
                match ev {
                    Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. }) => {
                        child.fence_signaled(fence_val);
                        let _ = child.send(Message::FrameRelease { epoch: 1, slot, fence_val });
                    }
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_reported_err = true;
                        break;
                    }
                    other => panic!("Failure::Reported(CorruptMedia) attendu sur silence v1, reçu {other:?}"),
                }
            }
        }
        assert!(
            got_reported_err,
            "le pont --packet-ipc doit signaler CorruptMedia dans un délai borné quand le canal v1 reste muet"
        );

        // Le processus pont s'est fermé : le producteur voit la fermeture du tube v1.
        let close_deadline = Instant::now() + Duration::from_secs(3);
        let mut producer_saw_close = false;
        while Instant::now() < close_deadline {
            if write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 1 }).is_err() {
                producer_saw_close = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(producer_saw_close, "le producteur doit voir la fermeture du tube v1 une fois le pont arrêté");
        child.stop();
    }

    // Cas 2 : le producteur ouvre le tube v1 et n'envoie rien (silence avant init).
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 silent before init");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        // Couvre `PACKET_INIT_IDLE_TIMEOUT` (12 s, > budget probe 10 s et < NoFrame 20 s).
        let deadline = Instant::now() + Duration::from_secs(16);
        let mut got_reported_err = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_millis(250)) {
                match ev {
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_reported_err = true;
                        break;
                    }
                    other => panic!("Failure::Reported(CorruptMedia) attendu sur silence avant init, reçu {other:?}"),
                }
            }
        }
        assert!(got_reported_err, "silence v1 avant init doit échouer en CorruptMedia dans un délai borné");

        let close_deadline = Instant::now() + Duration::from_secs(3);
        let mut producer_saw_close = false;
        while Instant::now() < close_deadline {
            if write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).is_err() {
                producer_saw_close = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(producer_saw_close, "le producteur doit voir la fermeture du tube v1 après timeout d'init");
        child.stop();
    }
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_future_epoch_in_held_slots_step_pause_and_after_eos_when_bridged_then_corrupt_media() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let staged = StagedDecodeBin::stage("future-epoch-hostile-states");

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);
    let make_init = |epoch| {
        PacketMessage::StreamInit(StreamInit {
            epoch,
            codec: Codec::H264,
            width: track.width,
            height: track.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: track.codec_private.clone(),
        })
    };

    // Sous-cas 1 : tous les slots GPU sont retenus (aucun FrameRelease).
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 held slots");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
        for pkt in track.samples.iter().take(20) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        assert!(matches!(next_message(&mut child), Message::PoolInit(_)));
        // Retient les 5 slots sans envoyer FrameRelease (signalisation fence pour éviter FenceTimeout).
        for _ in 0..5 {
            match next_message(&mut child) {
                Message::FrameReady { epoch: 1, fence_val, .. } => child.fence_signaled(fence_val),
                other => panic!("FrameReady attendu pour remplir le pool, reçu {other:?}"),
            }
        }

        // Envoie StreamInit(99) alors que le pool est plein ; aucun Seek(99) ne viendra.
        write_packet_message(&mut pipe_writer, &make_init(99)).unwrap();
        pipe_writer.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_corrupt = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_millis(200)) {
                match ev {
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_corrupt = true;
                        break;
                    }
                    other => panic!("CorruptMedia attendu avec slots retenus, reçu {other:?}"),
                }
            }
        }
        assert!(got_corrupt, "StreamInit d'époque future avec slots retenus doit expirer en CorruptMedia");
        child.stop();
        drop(pipe_writer);
    }

    // Sous-cas 2 : en pause Step (budget == 0).
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 step pause");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
        for pkt in track.samples.iter().take(20) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        pipe_writer.flush().unwrap();

        assert!(matches!(next_message(&mut child), Message::PoolInit(_)));
        child.send(Message::Step { epoch: 1 }).expect("Step");
        // Consomme l'unique image autorisée par Step puis prouve que la pause Step est effective :
        // même avec des trames disponibles dans le tube et tous les slots libérés, aucune image
        // supplémentaire n'est livrée avant l'injection de `StreamInit(99)`.
        match next_message(&mut child) {
            Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
            }
            other => panic!("FrameReady attendu après Step, reçu {other:?}"),
        }
        // Drene les éventuelles trames déjà en transit dans le tube avant le traitement de `Step`,
        // puis vérifie un silence stable (budget == 0) avant l'injection.
        let quiet_target = Duration::from_millis(200);
        let settle_deadline = Instant::now() + Duration::from_secs(2);
        let mut step_paused = false;
        while Instant::now() < settle_deadline {
            match child.next_event(quiet_target) {
                None => {
                    step_paused = true;
                    break;
                }
                Some(Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. })) => {
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                }
                Some(other) => panic!("attente pause Step avant injection, reçu {other:?}"),
            }
        }
        assert!(step_paused, "la pause Step (budget == 0) doit être effective avant l'injection de StreamInit(99)");

        // Envoie StreamInit(99) en pause Step ; aucun Seek(99) ne viendra.
        write_packet_message(&mut pipe_writer, &make_init(99)).unwrap();
        pipe_writer.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_corrupt = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_millis(200)) {
                match ev {
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_corrupt = true;
                        break;
                    }
                    other => panic!("CorruptMedia attendu en pause Step (aucune FrameReady permise), reçu {other:?}"),
                }
            }
        }
        assert!(got_corrupt, "StreamInit d'époque future en pause Step doit expirer en CorruptMedia");
        child.stop();
        drop(pipe_writer);
    }

    // Sous-cas 3 : après EOS.
    {
        let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 after eos");
        let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
        let mut child = spawn_confined_bridge(&staged, luid, None);
        child.open(&pipe_read_file, 1, 0).expect("Open");
        drop(pipe_read_file);

        write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
        for pkt in track.samples.iter().take(6) {
            write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
        }
        write_packet_message(&mut pipe_writer, &PacketMessage::Eos { epoch: 1 }).unwrap();
        pipe_writer.flush().unwrap();

        assert!(matches!(next_message(&mut child), Message::PoolInit(_)));
        loop {
            match next_message(&mut child) {
                Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                }
                Message::Eos { epoch: 1 } => break,
                other => panic!("FrameReady ou Eos attendu, reçu {other:?}"),
            }
        }

        // Envoie StreamInit(99) après EOS ; aucun Seek(99) ne viendra.
        write_packet_message(&mut pipe_writer, &make_init(99)).unwrap();
        pipe_writer.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_corrupt = false;
        while Instant::now() < deadline {
            if let Some(ev) = child.next_event(Duration::from_millis(200)) {
                match ev {
                    Event::Failed(Failure::Reported(ErrorCode::CorruptMedia)) => {
                        got_corrupt = true;
                        break;
                    }
                    other => panic!("CorruptMedia attendu après EOS, reçu {other:?}"),
                }
            }
        }
        assert!(got_corrupt, "StreamInit d'époque future après EOS doit expirer en CorruptMedia");
        child.stop();
        drop(pipe_writer);
    }
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d2_2_given_deferred_stream_init_when_64_more_packets_sent_then_limit_exceeded() {
    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let staged = StagedDecodeBin::stage("deferred-init-accounting");

    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 30);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);
    let make_init = |epoch| {
        PacketMessage::StreamInit(StreamInit {
            epoch,
            codec: Codec::H264,
            width: track.width,
            height: track.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: track.codec_private.clone(),
        })
    };

    let (pipe_reader, mut pipe_writer) = std::io::pipe().expect("pipe v1 deferred accounting");
    let pipe_read_file = File::from(OwnedHandle::from(pipe_reader));
    let mut child = spawn_confined_bridge(&staged, luid, None);
    child.open(&pipe_read_file, 1, 0).expect("Open");
    drop(pipe_read_file);

    write_packet_message(&mut pipe_writer, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
    write_packet_message(&mut pipe_writer, &make_init(1)).unwrap();
    for pkt in track.samples.iter().take(20) {
        write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt.clone())).unwrap();
    }
    write_packet_message(&mut pipe_writer, &make_init(2)).unwrap();
    pipe_writer.flush().unwrap();

    assert!(matches!(next_message(&mut child), Message::PoolInit(_)));
    // Consomme et libère toutes les trames de l'époque 1 pour que la file v1 soit vide et que
    // `StreamInit(2)` soit dépilé dans `deferred_init` avant l'envoi des 64 paquets suivants.
    let settle_deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < settle_deadline {
        if let Some(ev) = child.next_event(Duration::from_millis(100)) {
            match ev {
                Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. }) => {
                    child.fence_signaled(fence_val);
                    child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease");
                }
                other => panic!("FrameReady époque 1 attendu avant saturation, reçu {other:?}"),
            }
        }
    }

    // Envoie exactement 64 paquets derrière `deferred_init` (total retenu = 1 + 64 = 65 > 64).
    let mut pkt2 = track.samples[0].clone();
    pkt2.epoch = 2;
    for i in 0..MAX_PACKET_QUEUE_ITEMS {
        pkt2.pts_us = (i as i64) * 33_333;
        pkt2.dts_us = Some(pkt2.pts_us);
        if write_packet_message(&mut pipe_writer, &PacketMessage::VideoPacket(pkt2.clone())).is_err() {
            break;
        }
    }
    let _ = pipe_writer.flush();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got_limit = false;
    while Instant::now() < deadline {
        if let Some(ev) = child.next_event(Duration::from_millis(200)) {
            match ev {
                Event::Message(Message::FrameReady { epoch: 1, slot, fence_val, .. }) => {
                    child.fence_signaled(fence_val);
                    let _ = child.send(Message::FrameRelease { epoch: 1, slot, fence_val });
                }
                Event::Failed(Failure::Reported(ErrorCode::LimitExceeded)) => {
                    got_limit = true;
                    break;
                }
                other => panic!("LimitExceeded attendu (1 deferred_init + 64 paquets > 64), reçu {other:?}"),
            }
        }
    }
    assert!(got_limit, "le StreamInit différé doit être compté dans la borne de 64 trames");
    child.stop();
    drop(pipe_writer);
}

#[test]
#[ignore = "GPU D3D11 requis"]
fn cf2d3_4_packet_ipc_emits_hello_and_credits_over_duplex_pipe() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use utsushi_ipc::packet::{MAX_PACKET_QUEUE_BYTES, read_packet_message};
    use utsushi_process::create_duplex_pipe;

    let _lock = GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ensure_mf_runtime();
    let luid = default_luid();
    let staged = StagedDecodeBin::stage("ZZ-TEST-cf2d3-4-duplex");

    // 90 trames H.264 (> 64 trames, fenêtre de crédits v1) pour prouver que le producteur doit
    // attendre les `Credit` réels émis par `utsushi-decode --packet-ipc` sur le tube duplex.
    let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 90);
    let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);
    let (producer_end, decode_end) = create_duplex_pipe().expect("create_duplex_pipe");
    let (mut prod_in, mut prod_out) = producer_end.split().expect("split producer pipe");

    let mut child = spawn_confined_bridge(&staged, luid, None);
    child.open_pipe_duplex(&decode_end, 1, 0).expect("open_pipe_duplex");
    drop(decode_end);

    struct CreditPool {
        saw_hello: bool,
        credit_packets: usize,
        credit_bytes: usize,
        total_credit_msgs: u32,
        closed: bool,
    }
    let credits = Arc::new((
        Mutex::new(CreditPool {
            saw_hello: false,
            credit_packets: MAX_PACKET_QUEUE_ITEMS,
            credit_bytes: MAX_PACKET_QUEUE_BYTES,
            total_credit_msgs: 0,
            closed: false,
        }),
        Condvar::new(),
    ));

    let credits_reader = Arc::clone(&credits);
    let reader_thread = thread::spawn(move || {
        while let Ok(Some(msg)) = read_packet_message(&mut prod_in) {
            let mut st = credits_reader.0.lock().unwrap();
            match msg {
                PacketMessage::Hello { role: Role::Decode } => {
                    st.saw_hello = true;
                    credits_reader.1.notify_all();
                }
                PacketMessage::Credit { packets, bytes, .. } => {
                    st.credit_packets = st.credit_packets.saturating_add(packets as usize).min(MAX_PACKET_QUEUE_ITEMS);
                    st.credit_bytes = st.credit_bytes.saturating_add(bytes as usize).min(MAX_PACKET_QUEUE_BYTES);
                    st.total_credit_msgs = st.total_credit_msgs.saturating_add(1);
                    credits_reader.1.notify_all();
                }
                _ => {}
            }
        }
        let mut st = credits_reader.0.lock().unwrap();
        st.closed = true;
        credits_reader.1.notify_all();
    });

    let seek_trigger = Arc::new(AtomicBool::new(false));
    let seek_sent_epoch2 = Arc::new(AtomicU32::new(0));
    let credits_prod = Arc::clone(&credits);
    let seek_trigger_prod = Arc::clone(&seek_trigger);
    let seek_sent_prod = Arc::clone(&seek_sent_epoch2);

    let producer_thread = thread::spawn(move || {
        let wait_for_credit = |need_bytes: usize| -> bool {
            // Couvre `PACKET_INIT_IDLE_TIMEOUT` (12 s, > budget probe 10 s et < NoFrame 20 s).
            let deadline = Instant::now() + Duration::from_secs(16);
            let mut st = credits_prod.0.lock().unwrap();
            while !st.closed && (st.credit_packets == 0 || st.credit_bytes < need_bytes) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return false;
                }
                let (guard, _) = credits_prod.1.wait_timeout(st, rem).unwrap();
                st = guard;
            }
            if st.closed {
                return false;
            }
            st.credit_packets -= 1;
            st.credit_bytes -= need_bytes;
            true
        };

        // 1. Attend Hello(Decode) réel avant ou en parallèle de l'envoi.
        write_packet_message(&mut prod_out, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        let init1 = StreamInit {
            epoch: 1,
            codec: Codec::H264,
            width: track.width,
            height: track.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: track.codec_private.clone(),
        };
        let init1_msg = PacketMessage::StreamInit(init1);
        assert!(wait_for_credit(init1_msg.queued_bytes()), "crédit initial StreamInit(1)");
        write_packet_message(&mut prod_out, &init1_msg).unwrap();

        // Envoie les 90 trames de l'époque 1 en respectant strictement la fenêtre de crédits.
        for pkt in &track.samples {
            let msg = PacketMessage::VideoPacket(pkt.clone());
            assert!(wait_for_credit(msg.queued_bytes()), "attente de Credit réel bloquée sur époque 1");
            write_packet_message(&mut prod_out, &msg).unwrap();
            if seek_trigger_prod.load(Ordering::Acquire) {
                break;
            }
        }

        // Attend que le principal déclenche le Seek(2) après avoir consommé > 64 trames.
        let seek_deadline = Instant::now() + Duration::from_secs(10);
        while !seek_trigger_prod.load(Ordering::Acquire) {
            assert!(Instant::now() < seek_deadline, "timeout attente déclenchement Seek(2)");
            thread::sleep(Duration::from_millis(10));
        }

        // Époque 2 après Seek : StreamInit(2) + 30 trames + Eos(2).
        let init2 = StreamInit {
            epoch: 2,
            codec: Codec::H264,
            width: track.width,
            height: track.height,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: Rotation::Deg0,
            codec_private: track.codec_private.clone(),
        };
        let init2_msg = PacketMessage::StreamInit(init2);
        assert!(wait_for_credit(init2_msg.queued_bytes()), "crédit StreamInit(2)");
        write_packet_message(&mut prod_out, &init2_msg).unwrap();
        seek_sent_prod.store(2, Ordering::Release);

        for pkt in track.samples.iter().take(30) {
            let mut p2 = pkt.clone();
            p2.epoch = 2;
            let msg = PacketMessage::VideoPacket(p2);
            assert!(wait_for_credit(msg.queued_bytes()), "attente de Credit réel bloquée sur époque 2");
            write_packet_message(&mut prod_out, &msg).unwrap();
        }
        write_packet_message(&mut prod_out, &PacketMessage::Eos { epoch: 2 }).unwrap();
        prod_out.flush().unwrap();
    });

    assert!(matches!(next_message(&mut child), Message::PoolInit(_)));

    // Consomme 70 trames (> 64) en époque 1, ce qui force l'émission réelle de Credit v1.
    let mut epoch1_frames = 0usize;
    while epoch1_frames < 70 {
        match next_message(&mut child) {
            Message::FrameReady { epoch: 1, slot, fence_val, .. } => {
                epoch1_frames += 1;
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 1, slot, fence_val }).expect("FrameRelease ep1");
            }
            other => panic!("FrameReady époque 1 attendu (#{epoch1_frames}), reçu {other:?}"),
        }
    }

    // Déclenche Seek(2) côté décodeur et producteur.
    child.seek(2, SeekMode::Precise, 0).expect("Seek(2)");
    seek_trigger.store(true, Ordering::Release);

    let mut epoch2_frames = 0usize;
    let mut saw_eos2 = false;
    while !saw_eos2 {
        match next_message(&mut child) {
            Message::FrameReady { epoch: 2, slot, fence_val, .. } => {
                epoch2_frames += 1;
                child.fence_signaled(fence_val);
                child.send(Message::FrameRelease { epoch: 2, slot, fence_val }).expect("FrameRelease ep2");
            }
            Message::Eos { epoch: 2 } => {
                saw_eos2 = true;
            }
            other => panic!("FrameReady/Eos époque 2 attendu, reçu {other:?}"),
        }
    }

    producer_thread.join().expect("producer thread");
    child.stop();
    reader_thread.join().expect("reader thread");

    let st = credits.0.lock().unwrap();
    assert!(st.saw_hello, "CF2d.3-4 : utsushi-decode --packet-ipc doit émettre Hello(Decode) sur le tube duplex");
    assert!(
        st.total_credit_msgs >= 70,
        "CF2d.3-4 : au moins 70 messages Credit attendus, reçu {}",
        st.total_credit_msgs
    );
    assert!(epoch2_frames > 0, "CF2d.3-4 : au moins une image attendue après Seek(2)");
}

#[test]
#[ignore = "GPU D3D11 requis ; lancer en local"]
fn cf2d3_3_given_packet_pipe_eof_without_eos_then_bridge_exits_without_corrupt_media() {
    use utsushi_media::decoder::Exit;

    let luid = default_luid();

    // Cas 1 : EOF prématuré avant StreamInit (le pair ferme le tube avant que l'OS ne signale sa fin).
    {
        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
        let (pkt_r, pkt_w) = std::io::pipe().expect("pkt pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                pkt_r,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();
        // Ferme le canal paquets sans Hello/StreamInit ni Eos/Cancel.
        drop(pkt_w);

        let reply = read_message(&mut reply_r).unwrap();
        assert_eq!(reply, None, "EOF prématuré avant init ne doit pas émettre Message::Error (reçu {reply:?})");
        let res = bridge.join().expect("bridge join");
        assert!(matches!(res, Err(Exit::PrincipalGone)), "Exit::PrincipalGone attendu avant init, reçu {res:?}");
    }

    // Cas 2 : EOF prématuré en cours de lecture après StreamInit, sans Eos ni Cancel.
    {
        let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 10);
        let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
        let (pkt_r, mut pkt_w) = std::io::pipe().expect("pkt pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                pkt_r,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

        write_packet_message(&mut pkt_w, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pkt_w,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: track.width,
                height: track.height,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: track.codec_private.clone(),
            }),
        )
        .unwrap();
        write_packet_message(&mut pkt_w, &PacketMessage::VideoPacket(track.samples[0].clone())).unwrap();
        let _ = pkt_w.flush();

        assert!(matches!(read_message(&mut reply_r).unwrap(), Some(Message::PoolInit(_))));
        // Ferme le canal paquets sans Eos ni Cancel.
        drop(pkt_w);

        while let Some(msg) = read_message(&mut reply_r).unwrap() {
            assert!(
                !matches!(msg, Message::Error { .. }),
                "EOF prématuré après StreamInit ne doit pas émettre Message::Error (reçu {msg:?})"
            );
        }
        let res = bridge.join().expect("bridge join");
        assert!(matches!(res, Err(Exit::PrincipalGone)), "Exit::PrincipalGone attendu après StreamInit, reçu {res:?}");
    }

    // Cas 3 : tube cassé (`BrokenPipe`) sur le lecteur de paquets -> Exit::PrincipalGone, pas Error.
    {
        struct BrokenPipeReader;
        impl std::io::Read for BrokenPipeReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "broken pipe"))
            }
        }

        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                BrokenPipeReader,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

        let reply = read_message(&mut reply_r).unwrap();
        assert_eq!(reply, None, "BrokenPipe ne doit pas émettre Message::Error (reçu {reply:?})");
        let res = bridge.join().expect("bridge join");
        assert!(matches!(res, Err(Exit::PrincipalGone)), "Exit::PrincipalGone attendu sur BrokenPipe, reçu {res:?}");
    }

    // Cas 4 : EOF de transport au milieu d'une trame VideoPacket après StreamInit (fermeture du tube
    // en cours d'écriture par le démultiplexeur tué) -> Exit::PrincipalGone, pas Message::Error.
    {
        use std::io::Write as _;

        let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 10);
        let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
        let (pkt_r, mut pkt_w) = std::io::pipe().expect("pkt pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                pkt_r,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

        write_packet_message(&mut pkt_w, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pkt_w,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: track.width,
                height: track.height,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: track.codec_private.clone(),
            }),
        )
        .unwrap();
        let _ = pkt_w.flush();
        assert!(matches!(read_message(&mut reply_r).unwrap(), Some(Message::PoolInit(_))));

        // Écrit seulement la moitié d'une trame VideoPacket puis coupe le tube.
        let mut partial_wire = Vec::new();
        write_packet_message(&mut partial_wire, &PacketMessage::VideoPacket(track.samples[0].clone())).unwrap();
        pkt_w.write_all(&partial_wire[..partial_wire.len() / 2]).unwrap();
        let _ = pkt_w.flush();
        drop(pkt_w);

        while let Some(msg) = read_message(&mut reply_r).unwrap() {
            assert!(
                !matches!(msg, Message::Error { .. }),
                "EOF au milieu d'une trame ne doit pas émettre Message::Error (reçu {msg:?})"
            );
        }
        let res = bridge.join().expect("bridge join");
        assert!(
            matches!(res, Err(Exit::PrincipalGone)),
            "Exit::PrincipalGone attendu sur EOF en cours de trame, reçu {res:?}"
        );
    }

    // Cas 5 (contrôle négatif) : trame complète mais structurellement invalide après StreamInit
    // -> le pont doit bien émettre Message::Error { code: CorruptMedia }.
    {
        use std::io::Write as _;

        let spec = Spec::new(VideoCodec::H264, 320, 240, 30, 10);
        let track = extract_mp4_video_track(&video(spec), Codec::H264, 1, false);

        let (ctrl_r, mut ctrl_w) = std::io::pipe().expect("ctrl pipe");
        let (mut reply_r, mut reply_w) = std::io::pipe().expect("reply pipe");
        let (pkt_r, mut pkt_w) = std::io::pipe().expect("pkt pipe");

        let bridge = thread::spawn(move || {
            run_bridge_with_channel::<_, std::io::Sink>(
                BridgeConfig { luid, hevc_store_dir: None },
                None,
                ctrl_r,
                &mut reply_w,
                pkt_r,
                None,
            )
        });

        write_message(&mut ctrl_w, &Message::Hello { role: Role::Main }).unwrap();
        assert_eq!(read_message(&mut reply_r).unwrap(), Some(Message::Hello { role: Role::Decode }));
        write_message(&mut ctrl_w, &Message::Open { epoch: 1, file_handle: 1, start_us: 0 }).unwrap();

        write_packet_message(&mut pkt_w, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        write_packet_message(
            &mut pkt_w,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::H264,
                width: track.width,
                height: track.height,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: None,
                rotation: Rotation::Deg0,
                codec_private: track.codec_private.clone(),
            }),
        )
        .unwrap();
        let _ = pkt_w.flush();
        assert!(matches!(read_message(&mut reply_r).unwrap(), Some(Message::PoolInit(_))));

        // Trame complète sur le fil, mais trop courte pour contenir un en-tête VideoPacket.
        let invalid_payload = [PacketKind::VideoPacket.to_wire(), 0, 0, 0, 1];
        pkt_w.write_all(&(invalid_payload.len() as u32).to_le_bytes()).unwrap();
        pkt_w.write_all(&invalid_payload).unwrap();
        let _ = pkt_w.flush();

        let mut saw_corrupt = false;
        while let Some(msg) = read_message(&mut reply_r).unwrap() {
            if matches!(msg, Message::Error { code: ErrorCode::CorruptMedia }) {
                saw_corrupt = true;
            }
        }
        assert!(saw_corrupt, "une vraie trame invalide complète doit remonter ErrorCode::CorruptMedia");
        let res = bridge.join().expect("bridge join");
        assert!(
            matches!(res, Err(Exit::Failed(ref fail)) if fail.code == ErrorCode::CorruptMedia),
            "Exit::Failed(CorruptMedia) attendu sur trame invalide, reçu {res:?}"
        );
    }
}
