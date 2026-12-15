//! Tests d'intégration du sous-lot S.1 (`docs/LOT-SON.md`) :
//! - CS1 : poignée de main IPC v4, tampon circulaire PCM f32 anonyme, PTS monotones jusqu'à Eos, 0 fuite.
//! - CS2 : rejet version != 4, sample_rate hors [8000, 384000], channels > 8, tampon > 4 Mio, NaN/Inf.
//! - CS3 : confinement AppContainer `utsushi.audio` (TokenIsAppContainer == 1, CapabilityCount == 0),
//!   refus fichier par chemin, écriture poignée RO, TCP/UDP local, OpenProcess principal, 0 repli.
#![cfg(windows)]

use std::fs::{self, File};
use std::io::Write;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_audio::{PcmRingReader, RingError};
use utsushi_ipc::{Message, Peer, Role, SeekMode};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};

const WAIT: Duration = Duration::from_secs(15);

fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("création Supervisor"))
}

struct StagedExe {
    path: PathBuf,
}

impl StagedExe {
    fn stage_audio(tag: &str) -> Self {
        let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let dst = ac_dir.join(format!("ZZ-TEST-audio-{tag}-{}.exe", std::process::id()));
        fs::copy(&exe_src, &dst).expect("copie utsushi-audio dans dossier AC");
        Self { path: dst }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn create(name: &str, content: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-{name}-{}.bin", std::process::id()));
        let mut f = File::create(&path).expect("création fichier temporaire");
        f.write_all(content).expect("écriture fichier temporaire");
        Self { path }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn spawn_audio(exe: &Path, args: &[&str]) -> utsushi_process::Child {
    let spec = ChildSpec {
        exe: exe.to_path_buf(),
        args: args.iter().map(|s| (*s).into()).collect(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };
    supervisor().spawn(&spec, Peer::Audio, Timeouts::default()).expect("spawn utsushi-audio")
}

#[test]
fn cs1_poignee_de_main_v4_tampon_pcm_synthetique_et_zero_fuite() {
    let staged = StagedExe::stage_audio("cs1");
    let media = TempFile::create("son-s1", b"ZZ-TEST-AUDIO-SYNTH");

    let mut child = spawn_audio(staged.path(), &[]);
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

    let ro = File::open(&media.path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    let ring_init = match child.next_event(WAIT) {
        Some(Event::Message(Message::AudioRingInit(r))) => r,
        other => panic!("AudioRingInit attendu, reçu {other:?}"),
    };
    assert_eq!(ring_init.sample_rate, 48_000);
    assert_eq!(ring_init.channels, 2);

    let mut reader = PcmRingReader::from_child(&child, &ring_init).expect("import tampon PCM RO");
    let mut pcm = Vec::new();
    let mut pts_seen = Vec::new();
    let mut eos = false;

    while !eos {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                assert_eq!(epoch, 1);
                reader.read_validated_block(offset_bytes, frames, pts_us, &mut pcm).expect("bloc PCM valide");
                assert_eq!(pcm.len(), (frames as usize) * usize::from(ring_init.channels));
                assert!(pcm.iter().all(|s| s.is_finite()));
                assert!(pcm.iter().any(|s| s.abs() > 0.01), "signal synthétique non nul attendu");
                pts_seen.push(pts_us);
                child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("AudioBlockRelease");
            }
            Some(Event::Message(Message::Eos { epoch })) => {
                assert_eq!(epoch, 1);
                eos = true;
            }
            other => panic!("AudioBlockReady ou Eos attendu, reçu {other:?}"),
        }
    }
    assert_eq!(pts_seen, vec![0, 20_000, 40_000, 60_000], "PTS monotones attendus");
    let handles_before_seek = child.handle_count().expect("handle_count avant seek");

    // Vérifie Stats et SelectAudioTrack et Seek (époque 2).
    child.send(Message::Stats { epoch: 1 }).expect("Stats");
    match child.next_event(WAIT) {
        Some(Event::Message(Message::StatsReply { epoch: 1, video_bitrate_bps: 0, audio_bitrate_bps })) => {
            assert!(audio_bitrate_bps > 0);
        }
        other => panic!("StatsReply attendu, reçu {other:?}"),
    }
    child.send(Message::SelectAudioTrack { epoch: 1, track_index: 0 }).expect("SelectAudioTrack");
    reader.reset_pts();
    child.send(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 100_000 }).expect("Seek");

    let mut pts_after_seek = Vec::new();
    loop {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch: 2, offset_bytes, frames, pts_us })) => {
                reader.read_validated_block(offset_bytes, frames, pts_us, &mut pcm).expect("bloc après seek");
                pts_after_seek.push(pts_us);
                child.send(Message::AudioBlockRelease { epoch: 2, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 2 })) => break,
            other => panic!("bloc époque 2 ou Eos attendu, reçu {other:?}"),
        }
    }
    assert_eq!(pts_after_seek, vec![100_000, 120_000, 140_000, 160_000]);
    let handles_after_seek = child.handle_count().expect("handle_count après seek");
    assert_eq!(handles_after_seek, handles_before_seek, "aucune fuite de poignée dans le fils après seek");

    // Libération propre du tampon et arrêt du fils.
    drop(reader);
    child.stop();
}

#[test]
fn cs2_rejet_version_bornes_et_nan_inf() {
    let staged = StagedExe::stage_audio("cs2");
    let media = TempFile::create("son-cs2", b"ZZ-TEST-CS2");

    // 1. Version IPC != 4 -> rejet au Hello.
    {
        let mut child = spawn_audio(staged.path(), &["--test-fault", "bad-version"]);
        match child.next_event(WAIT) {
            Some(Event::Failed(Failure::Ipc(_))) => {}
            other => panic!("Failure::Ipc attendu pour bad-version, reçu {other:?}"),
        }
        assert!(!child.is_running());
    }

    // 2. sample_rate hors bornes, channels > 8, taille tampon > 4 Mio -> rejet sur AudioRingInit.
    for fault in ["bad-rate", "bad-channels", "bad-ring-size"] {
        let mut child = spawn_audio(staged.path(), &["--test-fault", fault]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        match child.next_event(WAIT) {
            Some(Event::Failed(Failure::Ipc(_))) => {}
            other => panic!("Failure::Ipc attendu pour {fault}, reçu {other:?}"),
        }
        assert!(!child.is_running(), "fils fautif {fault} doit être arrêté");
    }

    // 3. NaN et Inf dans le tampon PCM -> rejeté, jamais propagé, fils arrêté.
    for fault in ["nan", "inf"] {
        let mut child = spawn_audio(staged.path(), &["--test-fault", fault]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        let ring_init = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(r))) => r,
            other => panic!("AudioRingInit attendu pour {fault}, reçu {other:?}"),
        };
        let mut reader = PcmRingReader::from_child(&child, &ring_init).expect("import RO");
        let (offset_bytes, frames, pts_us) = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { offset_bytes, frames, pts_us, .. })) => {
                (offset_bytes, frames, pts_us)
            }
            other => panic!("AudioBlockReady attendu pour {fault}, reçu {other:?}"),
        };
        let mut out = vec![42.0f32];
        let err = reader.read_validated_block(offset_bytes, frames, pts_us, &mut out);
        assert!(matches!(err, Err(RingError::NonFiniteSample)), "attendu NonFiniteSample pour {fault}, reçu {err:?}");
        assert!(out.is_empty(), "aucun échantillon ne doit être propagé après {fault}");
        drop(reader);
        child.stop();
        assert!(!child.is_running());
    }

    // 4. Le principal reste utilisable : un fils sain fonctionne juste après.
    let mut healthy = spawn_audio(staged.path(), &[]);
    assert_eq!(healthy.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
    healthy.stop();
}

#[test]
fn cs3_confinement_appcontainer_strict_et_refus_sans_repli() {
    let staged = StagedExe::stage_audio("cs3");
    let media = TempFile::create("son-cs3-media", b"ZZ-TEST-MEDIA-RO");
    let secret = TempFile::create("secret", b"ZZ-TEST-SECRET-CONFIDENTIEL");

    // Témoins TCP et UDP locaux : aucun paquet ne doit être reçu depuis l'AppContainer.
    let tcp = TcpListener::bind("127.0.0.1:0").expect("TCP bind");
    tcp.set_nonblocking(true).expect("TCP nonblocking");
    let tcp_port = tcp.local_addr().unwrap().port();

    let udp = UdpSocket::bind("127.0.0.1:0").expect("UDP bind");
    udp.set_nonblocking(true).expect("UDP nonblocking");
    let udp_port = udp.local_addr().unwrap().port();

    let secret_str = secret.path.to_str().unwrap().to_string();
    let tcp_str = tcp_port.to_string();
    let udp_str = udp_port.to_string();
    let pid_str = std::process::id().to_string();

    let mut child =
        spawn_audio(staged.path(), &["--test-probe-confinement", &secret_str, &tcp_str, &udp_str, &pid_str]);

    // Vérification noyau du jeton AppContainer (CS3).
    let token = child.inspect_token().expect("inspect_token");
    assert!(token.is_app_container, "TokenIsAppContainer doit valoir 1");
    assert_eq!(token.capability_count, 0, "CapabilityCount doit valoir 0");
    assert!(child.matches_profile(&AppContainerProfile::AUDIO).expect("matches_profile"));

    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
    let ro = File::open(&media.path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    // Si toutes les opérations hostiles ont été refusées par Windows, le fils envoie Error::NotSupported (Failure::Reported).
    match child.next_event(WAIT) {
        Some(Event::Failed(Failure::Reported(utsushi_ipc::ErrorCode::NotSupported))) => {}
        other => panic!("sonde confinement CS3 échouée : reçu {other:?}"),
    }
    child.stop();

    // Confirme qu'aucune connexion TCP ni aucun datagramme UDP n'est parvenu au principal.
    assert!(tcp.accept().is_err(), "le fils confiné ne doit pas pouvoir ouvrir de connexion TCP locale");
    let mut udp_buf = [0u8; 32];
    assert!(udp.recv_from(&mut udp_buf).is_err(), "le fils confiné ne doit pas pouvoir envoyer d'UDP local");

    // Confirme qu'aucun repli hors AppContainer n'est toléré : un lancement direct échoue avec code 4.
    let status = Command::new(env!("CARGO_BIN_EXE_utsushi-audio")).status().expect("lancement direct");
    assert_eq!(status.code(), Some(4), "lancement hors AppContainer doit refuser avec code 4 (aucun repli)");
}
