//! Tests de recette et d'integration du lot F.6b.4 : AVI MPEG-4 Part 2 (Xvid / DivX) + MP3
//! avec les vrais fils confines AppContainer (`utsushi-analyze-child`, `utsushi-decode`, `utsushi-audio`).
//!
//! Donnees fictives et generees uniquement (`ZZ-TEST-*`), aucune donnee personnelle.
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command as ProcessCommand;
use std::rc::Rc;
use std::time::{Duration, Instant};

use commun::{Harness, Scratch, WAIT, child_exe, failure_kind, is_failed, is_started, positions};
use f2d4_commun::{
    GPU, RECETTE_LOCK, assert_packet_pair_confined_and_no_sockets, assert_zero_sockets_for_pids, direct_children,
    wait_for_zero_children,
};
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use utsushi_analyze::demux::avi::AviDemuxer;
use utsushi_analyze::probe;
use utsushi_app::engine::{Command, Event};
use utsushi_app::map;
use utsushi_ipc::{Codec, Container, ErrorCode, Message, Peer, PixelFormat, SeekMode, TrackKind};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event as ChildEvent, Policies, Supervisor, Timeouts,
    create_duplex_pipe, ensure_appcontainer_profile, profile_ac_dir,
};
use utsushi_render::{Presented, Renderer, RendererConfig, SourceProcess};
use utsushi_ui::{ErrorKind, Language, MainWindow, Texts};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn headless_main_window() -> MainWindow {
    let _ = slint::platform::set_platform(Box::new(Headless));
    MainWindow::new().expect("MainWindow sans ecran")
}

// --- Constructeurs AVI synthetiques en Rust pur (tests sans ffmpeg) -------------------------------------------

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), cur: 0, bits: 0 }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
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

fn build_vol(width: u16, height: u16, qpel: bool, gmc: bool, interlaced: bool) -> Vec<u8> {
    let mut out = vec![0x00, 0x00, 0x01, 0x20];
    let mut bw = BitWriter::new();
    bw.write_bits(0, 1); // random_accessible_vol
    bw.write_bits(1, 8); // video_object_type_indication
    bw.write_bits(1, 1); // is_object_layer_identifier = 1
    bw.write_bits(2, 4); // verid = 2
    bw.write_bits(1, 3); // priority
    bw.write_bits(1, 4); // aspect_ratio_info = 1:1
    bw.write_bits(1, 1); // vol_control_parameters = 1
    bw.write_bits(1, 2); // chroma_format = 4:2:0
    bw.write_bits(0, 1); // low_delay
    bw.write_bits(0, 1); // vbv_parameters = 0
    bw.write_bits(0, 2); // shape = rectangular
    bw.write_bits(1, 1); // marker
    bw.write_bits(30_000, 16); // vop_time_increment_resolution
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 1); // fixed_vop_rate = 0
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(width), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(height), 13);
    bw.write_bits(1, 1); // marker
    bw.write_bits(u32::from(interlaced), 1);
    bw.write_bits(1, 1); // obmc_disable
    let sprite_enable = if gmc { 2 } else { 0 };
    bw.write_bits(sprite_enable, 2);
    if gmc {
        bw.write_bits(1, 6);
        bw.write_bits(0, 2);
        bw.write_bits(0, 1);
    }
    bw.write_bits(0, 1); // not_8_bit = 0
    bw.write_bits(0, 1); // quant_type = 0
    bw.write_bits(u32::from(qpel), 1); // quarter_sample
    bw.write_bits(1, 1); // complexity_estimation_disable
    bw.write_bits(1, 1); // resync_marker_disable
    bw.write_bits(0, 1); // data_partitioned = 0
    bw.write_bits(0, 1); // newpred_enable = 0
    bw.write_bits(0, 1); // reduced_resolution_vop_enable = 0
    bw.write_bits(0, 1); // scalability = 0
    out.extend_from_slice(&bw.finish());
    out
}

fn make_i_vop(payload: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(0, 2); // VOP I
    bw.write_bits(0, 1); // modulo_time_base
    bw.write_bits(1, 1); // marker
    bw.write_bits(0, 15); // vop_time_increment
    bw.write_bits(1, 1); // marker
    bw.write_bits(1, 1); // vop_coded = 1
    let mut out = vec![0x00, 0x00, 0x01, 0xB6];
    out.extend_from_slice(&bw.finish());
    out.extend_from_slice(payload);
    out
}

fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(list_type);
    out.extend_from_slice(body);
    if !body.len().is_multiple_of(2) {
        out.push(0);
    }
    out
}

fn build_synth_avi_single_frame(fourcc: [u8; 4], width: u32, height: u32, vol: &[u8]) -> Vec<u8> {
    let mut frame = vol.to_vec();
    frame.extend_from_slice(&make_i_vop(&[0x55; 16]));

    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&33_333u32.to_le_bytes());
    avih[16..20].copy_from_slice(&1u32.to_le_bytes());
    avih[24..28].copy_from_slice(&1u32.to_le_bytes());
    avih[32..36].copy_from_slice(&width.to_le_bytes());
    avih[36..40].copy_from_slice(&height.to_le_bytes());

    let mut strh = [0u8; 56];
    strh[0..4].copy_from_slice(b"vids");
    strh[4..8].copy_from_slice(&fourcc);
    strh[20..24].copy_from_slice(&1u32.to_le_bytes());
    strh[24..28].copy_from_slice(&30u32.to_le_bytes());
    strh[32..36].copy_from_slice(&1u32.to_le_bytes());

    let mut strf = [0u8; 40];
    strf[0..4].copy_from_slice(&40u32.to_le_bytes());
    strf[4..8].copy_from_slice(&(width as i32).to_le_bytes());
    strf[8..12].copy_from_slice(&(height as i32).to_le_bytes());
    strf[16..20].copy_from_slice(&fourcc);

    let mut strl_body = Vec::new();
    push_chunk(&mut strl_body, b"strh", &strh);
    push_chunk(&mut strl_body, b"strf", &strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &strl_body));

    let mut movi_body = Vec::new();
    push_chunk(&mut movi_body, b"00dc", &frame);

    let mut idx1 = Vec::with_capacity(16);
    idx1.extend_from_slice(b"00dc");
    idx1.extend_from_slice(&0x10u32.to_le_bytes()); // AVIIF_KEYFRAME
    idx1.extend_from_slice(&4u32.to_le_bytes()); // offset relatif apres "movi"
    idx1.extend_from_slice(&(frame.len() as u32).to_le_bytes());

    let mut payload = b"AVI ".to_vec();
    payload.extend_from_slice(&make_list(b"hdrl", &hdrl_body));
    payload.extend_from_slice(&make_list(b"movi", &movi_body));
    push_chunk(&mut payload, b"idx1", &idx1);

    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    file.extend_from_slice(&payload);
    file
}

// --- Tests unitaires / contrat (sans GPU ni ffmpeg, executes par `cargo test --workspace`) --------------------

/// CF6b-5 : DIV3, DIV4, DIV5, MP42, MP43, MPG4, QPel, GMC et entrelace sont refuses avec un message clair
/// FR/EN pour l'utilisateur et sans fuite de chemin (C29).
#[test]
fn cf6b5_given_refused_fourccs_and_vol_options_then_clear_user_error_without_path() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let vol_ok = build_vol(320, 240, false, false, false);

    // 1. FourCC voisins MSMPEG4 : refuses des la sonde + check_probe -> ErrorKind::Unsupported.
    for fourcc in [*b"DIV3", *b"DIV4", *b"DIV5", *b"MP42", *b"MP43", *b"MPG4"] {
        let avi = build_synth_avi_single_frame(fourcc, 320, 240, &vol_ok);
        let info = probe(&mut Cursor::new(&avi)).expect("sonde AVI MSMPEG4");
        assert_eq!(info.container, Container::Avi);
        assert_eq!(info.video.as_ref().map(|v| v.codec), Some(Codec::Unknown), "{fourcc:?}");
        assert_eq!(map::check_probe(&info), Err(ErrorKind::Unsupported), "{fourcc:?}");
    }

    // 2. QPel, GMC, entrelace dans un AVI XVID : acceptes a la sonde mais refuses a l'ouverture du demux
    // avec UnsupportedProfile -> ErrorKind::UnsupportedVideoVariant (sans accuser la carte graphique).
    for (label, vol) in [
        ("QPel", build_vol(320, 240, true, false, false)),
        ("GMC", build_vol(320, 240, false, true, false)),
        ("entrelace", build_vol(320, 240, false, false, true)),
    ] {
        let avi = build_synth_avi_single_frame(*b"XVID", 320, 240, &vol);
        let info = probe(&mut Cursor::new(&avi)).expect("sonde AVI XVID");
        assert_eq!(map::check_probe(&info), Ok(()), "{label}");
        let err = AviDemuxer::open(Cursor::new(&avi)).err().expect("demux doit refuser");
        assert_eq!(err.code(), ErrorCode::UnsupportedProfile, "{label}: {err:?}");
        assert_eq!(
            map::kind_of_code_for_codec(err.code(), info.video.as_ref().map(|v| v.codec)),
            ErrorKind::UnsupportedVideoVariant,
            "{label}"
        );
    }

    // 3. Messages FR/EN verifies pour Unsupported, UnsupportedVideoVariant, UnsupportedProfile et DecoderFailed (CF6b-4 / CF6b-5, C29).
    let main = headless_main_window();
    let texts = main.global::<Texts>();
    for kind in [
        ErrorKind::Unsupported,
        ErrorKind::UnsupportedVideoVariant,
        ErrorKind::UnsupportedProfile,
        ErrorKind::DecoderFailed,
    ] {
        for lang in [Language::French, Language::English] {
            lang.apply().expect("apply lang");
            let title = texts.invoke_error_title(kind.id().into()).to_string();
            let detail = texts.invoke_error_detail(kind.id().into()).to_string();
            assert!(!title.is_empty(), "{kind:?} {lang:?}");
            assert!(!detail.is_empty(), "{kind:?} {lang:?}");
            for forbidden in ["C:\\", "ZZ-TEST", ".avi", "mp4sdecd"] {
                assert!(!title.contains(forbidden) && !detail.contains(forbidden), "C29 {kind:?}: {title} / {detail}");
            }
            if kind == ErrorKind::UnsupportedVideoVariant {
                let lower = format!("{title} {detail}").to_lowercase();
                assert!(
                    !lower.contains("carte graphique") && !lower.contains("graphics card"),
                    "UnsupportedVideoVariant ne doit pas accuser le GPU : {title} / {detail}"
                );
            }
        }
    }
    Language::French.apply().expect("retour FR");
}

// --- Aides e2e avec ffmpeg pour generer des AVI de synthese decodables par Mpeg4s Decoder MFT -----------------

fn generate_ffmpeg_avi(scratch: &Scratch, name: &str, extra_args: &[&str]) -> PathBuf {
    let path = scratch.path(name);
    let mut cmd = ProcessCommand::new("ffmpeg");
    cmd.args([
        "-y",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=512x272:rate=30000/1001:duration=3",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=3",
    ]);
    cmd.args(extra_args);
    cmd.arg(&path);
    let status = cmd.status().expect("ffmpeg doit etre disponible pour les tests e2e F.6b.4");
    assert!(status.success(), "ffmpeg a echoue pour {name}");
    assert!(path.is_file(), "fichier AVI non genere : {}", path.display());
    path
}

fn count_nvop_packets(avi: &[u8]) -> usize {
    let mut demux = AviDemuxer::open(Cursor::new(avi)).expect("AviDemuxer sur AVI synthetique");
    let mut nvops = 0usize;
    while let Some(pkt) = demux.next_packet().expect("next_packet") {
        if pkt.data.len() <= 8 {
            nvops += 1;
        }
    }
    nvops
}

fn audio_notices(events: &[Event]) -> Vec<ErrorKind> {
    events
        .iter()
        .filter_map(|e| if let Event::AudioNotice { error, .. } = e { Some(error.kind) } else { None })
        .collect()
}

fn audio_children() -> Vec<u32> {
    direct_children().into_iter().filter_map(|(pid, name)| name.starts_with("utsushi-audio").then_some(pid)).collect()
}

// --- Tests e2e confines AppContainer (GPU + vrais fils, lances par scripts/verify.ps1 ou --ignored) -----------

/// CF6b-1 + CF6b-6 : lecture de bout en bout d'un AVI Xvid packed bitstream avec N-VOPs et piste audio MP3,
/// sous vrais fils confines AppContainer (`utsushi-analyze-child`, `utsushi-decode`, `utsushi-audio`),
/// 0 socket reseau, pause, reprise, seek avant, seek arriere, puis fin de fichier (`Ended`).
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf6b1_given_xvid_packed_bitstream_and_mp3_avi_when_played_paused_sought_then_synced_to_eos() {
    let _ = GPU;
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("ZZ-TEST-f6b4-xvid-mp3");
    let avi_path = generate_ffmpeg_avi(
        &scratch,
        "ZZ-TEST-xvid-packed-mp3.avi",
        &[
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
            "-c:a",
            "libmp3lame",
            "-q:a",
            "4",
            "-ar",
            "48000",
            "-ac",
            "2",
        ],
    );

    // Preuve que le flux synthetique contient bien des N-VOPs (packed bitstream).
    let raw = std::fs::read(&avi_path).expect("lecture AVI synthetique");
    let nvop_count = count_nvop_packets(&raw);
    assert!(nvop_count > 0, "le flux Xvid packed bitstream doit contenir des N-VOPs");

    let mut harness = Harness::new();
    harness.open(&avi_path);
    let startup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(startup.last().is_some_and(is_started), "demarrage AVI Xvid+MP3 echoue : {startup:?}");

    // Verifier la sonde recue par le moteur.
    let probed = startup
        .iter()
        .find_map(|e| if let Event::Probed { info, .. } = e { Some(info.as_ref()) } else { None })
        .expect("Event::Probed attendu");
    assert_eq!(probed.container, Container::Avi);
    assert_eq!(probed.video.as_ref().map(|v| v.codec), Some(Codec::Mpeg4Part2));
    assert!(
        probed.tracks.iter().any(|t| t.kind == TrackKind::Audio && t.codec == Codec::Mp3),
        "piste MP3 attendue dans la sonde : {:?}",
        probed.tracks
    );

    // Verifier confinement AppContainer + 0 socket reseau (CF6b-6, C18) sur la paire video et le fils audio.
    assert_packet_pair_confined_and_no_sockets("CF6b-1/CF6b-6");
    let audio_pids = audio_children();
    assert_eq!(audio_pids.len(), 1, "un fils utsushi-audio confine doit tourner");
    assert_zero_sockets_for_pids(&audio_pids, "CF6b-1/audio");

    // Lecture nominale : positions monotones croissantes et aucun avis d'erreur audio.
    let play_ev = harness.collect(Duration::from_millis(800));
    assert!(failure_kind(&play_ev).is_none(), "erreur en lecture : {play_ev:?}");
    assert!(audio_notices(&play_ev).is_empty(), "aucun avis audio attendu : {play_ev:?}");
    let pos = positions(&play_ev);
    assert!(pos.len() >= 2, "plusieurs positions attendues en lecture : {pos:?}");
    for pair in pos.windows(2) {
        assert!(pair[1] >= pair[0], "inversion PTS en lecture : {pos:?}");
    }

    // Pause puis reprise.
    harness.engine.send(Command::Pause);
    let _ = harness.collect(Duration::from_millis(250));
    let paused_ev = harness.collect(Duration::from_millis(250));
    assert!(failure_kind(&paused_ev).is_none(), "erreur en pause : {paused_ev:?}");
    assert!(positions(&paused_ev).is_empty(), "aucune avance attendue en pause : {paused_ev:?}");

    harness.engine.send(Command::Resume);
    let resumed_ev = harness.collect(Duration::from_millis(400));
    assert!(failure_kind(&resumed_ev).is_none(), "erreur apres reprise : {resumed_ev:?}");
    assert!(!positions(&resumed_ev).is_empty(), "reprise doit faire avancer la position");

    // Seek avant vers 2 s.
    harness.seek(2_000_000);
    let after_fwd = harness.collect(Duration::from_millis(600));
    assert!(failure_kind(&after_fwd).is_none(), "erreur apres seek avant : {after_fwd:?}");
    let fwd_pos = positions(&after_fwd);
    assert!(fwd_pos.iter().any(|&us| us >= 1_800_000), "position apres seek avant attendue >= 1.8 s : {fwd_pos:?}");

    // Seek arriere vers 0.5 s.
    harness.seek(500_000);
    let after_bwd = harness.collect(Duration::from_millis(600));
    assert!(failure_kind(&after_bwd).is_none(), "erreur apres seek arriere : {after_bwd:?}");
    let bwd_pos = positions(&after_bwd);
    assert!(bwd_pos.iter().any(|&us| us < 1_800_000), "position apres seek arriere attendue < 1.8 s : {bwd_pos:?}");

    // Seek proche de la fin puis lecture jusqu'a Event::Ended (EOS).
    harness.seek(2_400_000);
    let eos_ev = harness.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Ended) || is_failed(e));
    assert!(matches!(eos_ev.last(), Some(Event::Ended)), "Event::Ended attendu en fin de fichier : {eos_ev:?}");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}

/// Piste son refusee (codec audio non supporte, ADPCM MS) dans un AVI Xvid :
/// un avis `UnsupportedAudio` est emis mais la video reste lisible jusqu'a la fermeture.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn f6b4_given_xvid_avi_with_unsupported_audio_when_opened_then_video_plays_with_audio_notice() {
    let _ = GPU;
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("ZZ-TEST-f6b4-bad-audio");
    let avi_path = generate_ffmpeg_avi(
        &scratch,
        "ZZ-TEST-xvid-adpcm.avi",
        &["-c:v", "libxvid", "-vtag", "XVID", "-g", "30", "-b:v", "400k", "-c:a", "adpcm_ms"],
    );

    let mut harness = Harness::new();
    harness.open(&avi_path);
    let startup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(startup.last().is_some_and(is_started), "video Xvid doit demarrer malgre audio refuse : {startup:?}");

    let mut all = startup;
    all.extend(harness.collect(Duration::from_millis(800)));
    assert!(failure_kind(&all).is_none(), "la video ne doit pas echouer : {all:?}");
    assert_eq!(audio_notices(&all), vec![ErrorKind::UnsupportedAudio], "un avis UnsupportedAudio attendu : {all:?}");
    assert!(!positions(&all).is_empty(), "la video doit avancer sans son");

    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "processus restants : {:?}", direct_children());
}

/// CF6b-5 bout en bout avec les vrais fils confines : DIV3, MP43, MPG4, QPel, GMC et entrelace
/// echouent proprement, sans blocage ni fils survivants, et le moteur reste reutilisable.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf6b5_given_refused_avi_variants_when_opened_in_engine_then_failed_cleanly_and_engine_reusable() {
    let _ = GPU;
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("ZZ-TEST-f6b4-refus");
    let vol_ok = build_vol(320, 240, false, false, false);

    let mut harness = Harness::new();

    for (name, fourcc, vol, expected) in [
        ("ZZ-TEST-div3.avi", *b"DIV3", vol_ok.clone(), ErrorKind::Unsupported),
        ("ZZ-TEST-mp43.avi", *b"MP43", vol_ok.clone(), ErrorKind::Unsupported),
        ("ZZ-TEST-mpg4.avi", *b"MPG4", vol_ok.clone(), ErrorKind::Unsupported),
        ("ZZ-TEST-qpel.avi", *b"XVID", build_vol(320, 240, true, false, false), ErrorKind::UnsupportedVideoVariant),
        ("ZZ-TEST-gmc.avi", *b"XVID", build_vol(320, 240, false, true, false), ErrorKind::UnsupportedVideoVariant),
        (
            "ZZ-TEST-interlaced.avi",
            *b"XVID",
            build_vol(320, 240, false, false, true),
            ErrorKind::UnsupportedVideoVariant,
        ),
    ] {
        let path = scratch.write(name, &build_synth_avi_single_frame(fourcc, 320, 240, &vol));
        let t0 = Instant::now();
        harness.open(&path);
        let ev = harness.wait_for(Duration::from_secs(10), |e| is_failed(e) || is_started(e));
        assert!(t0.elapsed() < Duration::from_secs(10), "delai excessif sur {name}");
        assert_eq!(failure_kind(&ev), Some(expected), "refus attendu {expected:?} pour {name}, recu {ev:?}");
        assert!(
            wait_for_zero_children(Duration::from_secs(5)),
            "fils survivants apres {name} : {:?}",
            direct_children()
        );
    }

    // Le moteur reste utilisable pour un AVI valide ensuite.
    let valid_path = generate_ffmpeg_avi(
        &scratch,
        "ZZ-TEST-xvid-apres-refus.avi",
        &["-c:v", "libxvid", "-vtag", "XVID", "-g", "30", "-b:v", "400k", "-an"],
    );
    harness.open(&valid_path);
    let started = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(started.last().is_some_and(is_started), "moteur doit rester reutilisable : {started:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "fils survivants apres Close");
}

/// F.6b.4 : lecture de bout en bout (fils confines AppContainer + GPU) de videos Xvid dont les dimensions
/// ne sont pas multiples de 16 (`640x358`, `636x476`) ainsi qu'un multiple de 16 (`624x352`).
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn f6b4_given_non_mod16_and_mod16_xvid_avis_when_played_confined_then_exact_dimensions_and_eos() {
    let _ = GPU;
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("ZZ-TEST-f6b4-non-mod16");
    let mut harness = Harness::new();

    for (w, h) in [(624u32, 352u32), (640, 358), (636, 476)] {
        let name = format!("ZZ-TEST-xvid-{w}x{h}.avi");
        let path = scratch.path(&name);
        let status = ProcessCommand::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={w}x{h}:rate=25:duration=1"),
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1",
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
                "-c:a",
                "libmp3lame",
                "-q:a",
                "4",
                "-ar",
                "48000",
                "-ac",
                "2",
            ])
            .arg(&path)
            .status()
            .expect("ffmpeg requis pour test non-mod16");
        assert!(status.success(), "ffmpeg a echoue pour {w}x{h}");

        harness.open(&path);
        let startup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(startup.last().is_some_and(is_started), "{w}x{h} : demarrage echoue : {startup:?}");

        let probed = startup
            .iter()
            .find_map(|e| if let Event::Probed { info, .. } = e { Some(info.as_ref()) } else { None })
            .expect("Event::Probed attendu");
        let vid = probed.video.as_ref().expect("piste video attendue");
        assert_eq!((vid.width, vid.height), (w, h), "dimensions sondees exactes attendues pour {w}x{h}");
        assert_eq!(vid.codec, Codec::Mpeg4Part2);

        let eos_ev = harness.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(matches!(eos_ev.last(), Some(Event::Ended)), "{w}x{h} : Event::Ended attendu : {eos_ev:?}");
        assert!(audio_notices(&eos_ev).is_empty(), "{w}x{h} : aucun avis audio attendu");

        harness.engine.send(Command::Close);
        assert!(
            wait_for_zero_children(Duration::from_secs(10)),
            "{w}x{h} : processus restants : {:?}",
            direct_children()
        );
    }
}

/// F.6b.4 : controle des dimensions exactes (640x358 non-mod16) ET du contenu video rendu a deux instants
/// connus (rouge a t=0 s, bleu apres seek a t=1,2 s) avec les vrais fils confines AppContainer + GPU.
#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn f6b4_given_xvid_color_switch_avi_when_decoded_and_rendered_then_exact_dimensions_and_expected_distinct_frames() {
    let _ = GPU;
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (w, h) = (640u32, 358u32);
    let scratch = Scratch::new("ZZ-TEST-f6b4-pixels");
    let avi_path = scratch.path("ZZ-TEST-xvid-red-blue-640x358.avi");

    // 1 s rouge puis 1 s bleu en Xvid 640x358 (non-mod16), cle toutes les 25 images (1 s).
    let status = ProcessCommand::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=red:s={w}x{h}:r=25:d=1"),
            "-f",
            "lavfi",
            "-i",
            &format!("color=c=blue:s={w}x{h}:r=25:d=1"),
            "-filter_complex",
            "[0:v][1:v]concat=n=2:v=1:a=0[v]",
            "-map",
            "[v]",
            "-c:v",
            "libxvid",
            "-vtag",
            "XVID",
            "-g",
            "25",
            "-b:v",
            "800k",
            "-an",
        ])
        .arg(&avi_path)
        .status()
        .expect("ffmpeg requis pour le test de contenu video F.6b.4");
    assert!(status.success(), "ffmpeg a echoue sur le flux rouge/bleu {w}x{h}");

    // Copier les binaires dans le dossier AC de chaque profil AppContainer (comme Harness).
    let stage = |profile: &AppContainerProfile, exe_name: &str| -> (PathBuf, PathBuf) {
        ensure_appcontainer_profile(profile).expect("profil AppContainer");
        let dir = profile_ac_dir(profile)
            .expect("dossier AC")
            .join(format!("ZZ-TEST-f6b4-px-{}-{exe_name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier stage");
        let src = child_exe(exe_name);
        let dst = dir.join(src.file_name().expect("nom exe"));
        std::fs::copy(&src, &dst).expect("copie exe");
        (dir, dst)
    };
    let (analyze_dir, analyze_exe) = stage(&AppContainerProfile::ANALYZE, "utsushi-analyze-child");
    let (decode_dir, decode_exe) = stage(&AppContainerProfile::DECODE, "utsushi-decode");
    struct CleanupDirs(Vec<PathBuf>);
    impl Drop for CleanupDirs {
        fn drop(&mut self) {
            for d in &self.0 {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }
    let _cleanup = CleanupDirs(vec![analyze_dir, decode_dir]);

    let sup = Supervisor::new().expect("Supervisor");
    let mut renderer = Renderer::new(RendererConfig::default(), None).expect("Renderer::new");
    let luid = renderer.luid();
    let timeouts = Timeouts::default();

    let (analyze_pipe, decode_pipe) = create_duplex_pipe().expect("create_duplex_pipe");
    let mut demux = sup.spawn_demux_stream(analyze_exe, &analyze_pipe, timeouts).expect("spawn demux");
    drop(analyze_pipe);

    let decode_spec = ChildSpec {
        exe: decode_exe,
        args: vec!["--luid".into(), format!("{luid:x}"), "--packet-ipc".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };
    let mut decode = sup.spawn(&decode_spec, Peer::Decode, timeouts).expect("spawn decode");

    let file = File::open(&avi_path).expect("open avi");
    let mut decode_pipe = Some(decode_pipe);
    let mut demux_opened = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    let pool = loop {
        assert!(Instant::now() < deadline, "timeout attente PoolInit");
        if let Some(ev) = demux.next_event(Duration::from_millis(5)) {
            match ev {
                ChildEvent::Message(Message::Hello { .. }) if !demux_opened => {
                    demux.open(&file, 1, 0).expect("open demux");
                    demux_opened = true;
                }
                ChildEvent::Message(Message::Probe(_)) => {}
                ChildEvent::Failed(f) => panic!("demux a echoue avant PoolInit: {f:?}"),
                other => panic!("evenement demux inattendu: {other:?}"),
            }
        }
        if let Some(ev) = decode.next_event(Duration::from_millis(5)) {
            match ev {
                ChildEvent::Message(Message::Hello { .. }) => {
                    let pipe = decode_pipe.take().expect("decode_pipe");
                    decode.open_pipe_duplex(&pipe, 1, 0).expect("open_pipe_duplex");
                    drop(pipe);
                }
                ChildEvent::Message(Message::PoolInit(pool)) => break pool,
                ChildEvent::Failed(f) => panic!("decode a echoue avant PoolInit: {f:?}"),
                other => panic!("evenement decode inattendu avant PoolInit: {other:?}"),
            }
        }
    };

    assert_eq!((pool.width, pool.height), (w, h), "dimensions exactes du PoolInit");
    assert_eq!(pool.pixel_format, PixelFormat::Nv12, "format NV12 attendu");
    renderer.import_pool(&pool, SourceProcess::Child(&decode)).expect("import_pool");

    let wait_frame = |demux: &mut utsushi_process::DemuxChild,
                      decode: &mut utsushi_process::Child,
                      epoch: u32|
     -> (u32, u64, i64) {
        let dl = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < dl, "timeout attente FrameReady epoch={epoch}");
            while let Some(ev) = demux.next_event(Duration::ZERO) {
                if let ChildEvent::Failed(f) = ev
                    && !matches!(f, utsushi_process::Failure::Exited(0))
                {
                    panic!("demux a echoue sur epoch={epoch}: {f:?}");
                }
            }
            if let Some(ev) = decode.next_event(Duration::from_millis(5)) {
                match ev {
                    ChildEvent::Message(Message::FrameReady { epoch: e, slot, fence_val, pts_us }) if e == epoch => {
                        return (slot, fence_val, pts_us);
                    }
                    ChildEvent::Message(Message::FrameReady { epoch: old, slot, fence_val, .. }) if old < epoch => {
                        let _ = decode.send(Message::FrameRelease { epoch: old, slot, fence_val });
                    }
                    ChildEvent::Failed(f) => panic!("decode a echoue sur epoch={epoch}: {f:?}"),
                    _ => {}
                }
            }
        }
    };

    // Instant 1 (t ~ 0 s) : image rouge aux dimensions exactes 640x358.
    let (slot1, fence1, _pts1) = wait_frame(&mut demux, &mut decode, 1);
    decode.fence_signaled(fence1);
    assert_eq!(renderer.show(slot1, fence1).expect("show 1"), Presented::Yes);
    let cap1 = renderer.capture().expect("capture 1");
    assert_eq!((cap1.width, cap1.height), (w, h), "dimensions capture 1");
    let px1 = cap1.rgb(w / 2, h / 2);
    assert!(px1[0] > 180 && px1[1] < 60 && px1[2] < 60, "image t=0 s attendue rouge, obtenu RGB={px1:?}");

    // Instant 2 (seek vers t=1,2 s) : image bleue aux dimensions exactes 640x358, distincte de t=0 s.
    renderer.quiesce_for_seek().expect("quiesce_for_seek");
    decode.seek(2, SeekMode::Keyframe, 1_200_000).expect("seek decode");
    demux.seek(2, SeekMode::Keyframe, 1_200_000).expect("seek demux");
    let (slot2, fence2, _pts2) = wait_frame(&mut demux, &mut decode, 2);
    decode.fence_signaled(fence2);
    assert_eq!(renderer.show(slot2, fence2).expect("show 2"), Presented::Yes);
    let cap2 = renderer.capture().expect("capture 2");
    assert_eq!((cap2.width, cap2.height), (w, h), "dimensions capture 2");
    let px2 = cap2.rgb(w / 2, h / 2);
    assert!(px2[2] > 180 && px2[0] < 60 && px2[1] < 60, "image t=1.2 s attendue bleue, obtenu RGB={px2:?}");
    assert_ne!(cap1.bgra, cap2.bgra, "les deux images rendues doivent etre distinctes");

    drop(renderer);
    drop(decode);
    drop(demux);
    assert!(wait_for_zero_children(Duration::from_secs(10)), "fils restants : {:?}", direct_children());
}
