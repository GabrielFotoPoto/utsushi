//! Tests d'intégration du sous-lot S.1 (`docs/LOT-SON.md`) :
//! - CS1 : poignée de main IPC v4, tampon circulaire PCM f32 anonyme créé par le principal (`SEC_COMMIT`),
//!   PTS monotones jusqu'à Eos, 0 fuite de poignée, 0 socket ouvert par le fils audio (C18).
//! - CS2 : rejet version != 4, sample_rate hors [8000, 384000], channels > 8, tampon > 4 Mio, NaN/Inf,
//!   rejet de toute section fournie par le fils, coupure sur rafale de blocs au-delà de la borne,
//!   refus de libération d'un bloc inconnu ou déjà libéré.
//! - CS3 : confinement AppContainer `utsushi.audio` (TokenIsAppContainer == 1, CapabilityCount == 0),
//!   refus Windows précis (fichier par chemin, écriture poignée RO, TCP/UDP local avec `WSAEACCES` /
//!   `ERROR_ACCESS_DENIED`, `OpenProcess` principal), 0 repli.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use utsushi_audio::{PcmRingReader, RingError};
use utsushi_ipc::{IpcError, Message, Peer, Role, SeekMode};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Failure, Policies, SendError, SpawnError, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDP6TABLE_OWNER_PID, MIB_UDPROW_OWNER_PID,
    MIB_UDPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

const WAIT: Duration = Duration::from_secs(15);
const RING_CAPACITY_BYTES: u32 = 64 * 1024;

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

fn spawn_audio(exe: &Path, args: &[&str]) -> (utsushi_process::Child, PcmRingReader, u64) {
    let reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("création section PCM côté principal");
    let spec = ChildSpec {
        exe: exe.to_path_buf(),
        args: args.iter().map(|s| (*s).into()).collect(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };
    let (child, expected_handle) = supervisor()
        .spawn_with_section(&spec, Peer::Audio, reader.section_handle(), reader.capacity_bytes(), Timeouts::default())
        .expect("spawn_with_section utsushi-audio");
    (child, reader, expected_handle)
}

mod sealed {
    use windows::Win32::NetworkManagement::IpHelper::{
        MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID,
    };

    /// Trait scellé restreignant la lecture d'octets bruts aux quatre lignes POD des tables réseau Windows.
    /// Chacune ne contient que des entiers / tableaux d'octets sans invariant de validité.
    pub trait NetworkTableRow: Copy {
        fn owning_pid(&self) -> u32;
    }

    impl NetworkTableRow for MIB_TCPROW_OWNER_PID {
        fn owning_pid(&self) -> u32 {
            self.dwOwningPid
        }
    }

    impl NetworkTableRow for MIB_TCP6ROW_OWNER_PID {
        fn owning_pid(&self) -> u32 {
            self.dwOwningPid
        }
    }

    impl NetworkTableRow for MIB_UDPROW_OWNER_PID {
        fn owning_pid(&self) -> u32 {
            self.dwOwningPid
        }
    }

    impl NetworkTableRow for MIB_UDP6ROW_OWNER_PID {
        fn owning_pid(&self) -> u32 {
            self.dwOwningPid
        }
    }
}

/// Parcourt une table réseau Windows brute sans exiger d'alignement et en bornant `dwNumEntries`
/// à la taille réellement présente dans `buf`.
fn count_rows_for_pid<Row: sealed::NetworkTableRow>(buf: &[u8], rows_offset: usize, pid: u32) -> usize {
    if buf.len() < std::mem::size_of::<u32>() || buf.len() < rows_offset {
        return 0;
    }
    let declared = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let row_size = std::mem::size_of::<Row>();
    let max_rows = (buf.len() - rows_offset) / row_size;
    let count = declared.min(max_rows);
    let mut matches = 0;
    for i in 0..count {
        let offset = rows_offset + i * row_size;
        // SAFETY : `offset + row_size <= buf.len()` garanti par `i < count <= max_rows`,
        // `read_unaligned` n'exige aucun alignement du tampon `buf`, et `Row: sealed::NetworkTableRow`
        // limite ce helper aux quatre structures C POD Windows où toute séquence d'octets est valide.
        let row = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<Row>()) };
        if row.owning_pid() == pid {
            matches += 1;
        }
    }
    matches
}

/// Compte les sockets TCP (IPv4 + IPv6) et UDP (IPv4 + IPv6) ouverts par `pid` (C18).
fn count_pid_sockets(pid: u32) -> (usize, usize) {
    fn query_table(fetch: impl Fn(Option<*mut std::ffi::c_void>, *mut u32) -> u32) -> Vec<u8> {
        let mut size = 0u32;
        let first = fetch(None, &mut size);
        if first != ERROR_INSUFFICIENT_BUFFER.0 && first != NO_ERROR.0 {
            panic!("échec interrogation table réseau Windows : code {first}");
        }
        if size == 0 {
            return Vec::new();
        }
        let mut cap = (size as usize) + 4096;
        loop {
            let mut buf = vec![0u8; cap];
            let mut len = buf.len() as u32;
            let res = fetch(Some(buf.as_mut_ptr().cast()), &mut len);
            if res == ERROR_INSUFFICIENT_BUFFER.0 {
                cap = (len as usize).max(cap * 2);
                continue;
            }
            assert_eq!(res, NO_ERROR.0, "échec lecture table réseau Windows : code {res}");
            buf.truncate((len as usize).min(buf.len()));
            return buf;
        }
    }

    let tcp4 = query_table(|ptr, len| unsafe {
        GetExtendedTcpTable(ptr, len, false, u32::from(AF_INET.0), TCP_TABLE_OWNER_PID_ALL, 0)
    });
    let tcp6 = query_table(|ptr, len| unsafe {
        GetExtendedTcpTable(ptr, len, false, u32::from(AF_INET6.0), TCP_TABLE_OWNER_PID_ALL, 0)
    });
    let tcp_count =
        count_rows_for_pid::<MIB_TCPROW_OWNER_PID>(&tcp4, std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table), pid)
            + count_rows_for_pid::<MIB_TCP6ROW_OWNER_PID>(
                &tcp6,
                std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
                pid,
            );

    let udp4 = query_table(|ptr, len| unsafe {
        GetExtendedUdpTable(ptr, len, false, u32::from(AF_INET.0), UDP_TABLE_OWNER_PID, 0)
    });
    let udp6 = query_table(|ptr, len| unsafe {
        GetExtendedUdpTable(ptr, len, false, u32::from(AF_INET6.0), UDP_TABLE_OWNER_PID, 0)
    });
    let udp_count =
        count_rows_for_pid::<MIB_UDPROW_OWNER_PID>(&udp4, std::mem::offset_of!(MIB_UDPTABLE_OWNER_PID, table), pid)
            + count_rows_for_pid::<MIB_UDP6ROW_OWNER_PID>(
                &udp6,
                std::mem::offset_of!(MIB_UDP6TABLE_OWNER_PID, table),
                pid,
            );

    (tcp_count, udp_count)
}

/// Sonde continue C18 : relève les tables TCP/UDP Windows en arrière-plan pendant toute la durée du flux
/// afin de détecter un socket ouvert puis refermé entre deux points de contrôle.
struct SocketWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<(usize, usize, usize)>>,
}

impl SocketWatcher {
    fn start(pid: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut max_tcp = 0usize;
            let mut max_udp = 0usize;
            let mut samples = 0usize;
            while !stop_bg.load(Ordering::Relaxed) {
                let (tcp, udp) = count_pid_sockets(pid);
                max_tcp = max_tcp.max(tcp);
                max_udp = max_udp.max(udp);
                samples += 1;
                thread::sleep(Duration::from_millis(2));
            }
            (max_tcp, max_udp, samples)
        });
        Self { stop, handle: Some(handle) }
    }

    fn finish(mut self) -> (usize, usize, usize) {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.take().expect("join SocketWatcher").join().expect("panique SocketWatcher")
    }
}

impl Drop for SocketWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn cs1_poignee_de_main_v4_tampon_pcm_synthetique_et_zero_fuite() {
    // Auto-vérification du détecteur C18 : deux sockets ouverts dans le principal doivent être vus.
    let _probe_tcp = TcpListener::bind("127.0.0.1:0").expect("témoin TCP C18");
    let _probe_udp = UdpSocket::bind("127.0.0.1:0").expect("témoin UDP C18");
    let (self_tcp, self_udp) = count_pid_sockets(std::process::id());
    assert!(self_tcp >= 1 && self_udp >= 1, "le détecteur C18 doit voir nos sockets témoins ({self_tcp}, {self_udp})");

    let staged = StagedExe::stage_audio("cs1");
    let media = TempFile::create("son-s1", b"ZZ-TEST-AUDIO-SYNTH");

    let (mut child, mut reader, expected_handle) = spawn_audio(staged.path(), &["--test-synth"]);
    // C18 : preuve structurelle (AppContainer sans aucune capacité réseau, 0 capability)
    // combinée à une surveillance continue des tables TCP/UDP pendant toute la lecture.
    let token = child.inspect_token().expect("inspect_token cs1");
    assert!(token.is_app_container && token.capability_count == 0, "C18 : AppContainer sans capacité réseau requis");
    let socket_watcher = SocketWatcher::start(child.pid());
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

    let ro = File::open(&media.path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    let ring_init = match child.next_event(WAIT) {
        Some(Event::Message(Message::AudioRingInit(r))) => r,
        other => panic!("AudioRingInit attendu, reçu {other:?}"),
    };
    assert_eq!(ring_init.sample_rate, 48_000);
    assert_eq!(ring_init.channels, 2);

    reader.accept_init(&ring_init, expected_handle).expect("validation AudioRingInit");
    // C18 : aucun socket TCP ni UDP ouvert par le fils audio en fonctionnement normal.
    assert_eq!(
        count_pid_sockets(child.pid()),
        (0, 0),
        "C18 : le fils audio ne doit ouvrir aucun socket TCP/UDP en fonctionnement normal"
    );

    let mut pcm = Vec::new();
    let mut pts_seen = Vec::new();
    let mut eos = false;

    while !eos {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                assert_eq!(epoch, 1);
                assert_eq!(count_pid_sockets(child.pid()), (0, 0), "C18 : 0 socket pendant la lecture (époque 1)");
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
    // Vérifie à nouveau C18 après le flux complet.
    assert_eq!(count_pid_sockets(child.pid()), (0, 0), "C18 : toujours 0 socket après streaming");
    let handles_before_seek = child.handle_count().expect("handle_count avant seek");

    // Vérifie Stats et SelectAudioTrack et Seek (époque 2).
    child.send(Message::Stats { epoch: 1 }).expect("Stats");
    match child.next_event(WAIT) {
        Some(Event::Message(Message::StatsReply { epoch: 1, video_bitrate_bps: 0, audio_bitrate_bps })) => {
            assert!(audio_bitrate_bps > 0);
        }
        other => panic!("StatsReply attendu, reçu {other:?}"),
    }
    child.send(Message::SelectAudioTrack { epoch: 1, track_id: 1 }).expect("SelectAudioTrack");
    reader.reset_pts();
    child.send(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 100_000 }).expect("Seek");

    let mut pts_after_seek = Vec::new();
    loop {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch: 2, offset_bytes, frames, pts_us })) => {
                assert_eq!(count_pid_sockets(child.pid()), (0, 0), "C18 : 0 socket pendant la lecture (époque 2)");
                reader.read_validated_block(offset_bytes, frames, pts_us, &mut pcm).expect("bloc après seek");
                pts_after_seek.push(pts_us);
                child.send(Message::AudioBlockRelease { epoch: 2, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 2 })) => break,
            // Le fils répond à la sélection (refus typé s'il a déjà fini l'époque 1) : la réponse peut s'intercaler.
            Some(Event::Message(Message::AudioTrackReply { epoch: 1, track_id: 1, .. })) => {}
            other => panic!("bloc époque 2 ou Eos attendu, reçu {other:?}"),
        }
    }
    assert_eq!(pts_after_seek, vec![100_000, 120_000, 140_000, 160_000]);
    let handles_after_seek = child.handle_count().expect("handle_count après seek");
    assert_eq!(handles_after_seek, handles_before_seek, "aucune fuite de poignée dans le fils après seek");
    let (max_tcp, max_udp, samples) = socket_watcher.finish();
    assert!(samples >= 1, "la sonde continue C18 doit avoir effectué au moins un relevé");
    assert_eq!((max_tcp, max_udp), (0, 0), "C18 : aucun socket TCP/UDP observé sur {samples} relevés continus");

    // Libération propre du tampon et arrêt du fils.
    drop(reader);
    child.stop();
}

#[test]
fn given_a_decoder_call_that_never_returns_when_watched_in_the_sandbox_then_the_child_exits_with_its_own_code() {
    let staged = StagedExe::stage_audio("stuck");
    let started = std::time::Instant::now();
    let (mut child, _reader, _expected) = spawn_audio(staged.path(), &["--test-stuck-decoder"]);
    loop {
        match child.next_event(WAIT) {
            Some(Event::Failed(Failure::Exited(code))) => {
                assert_eq!(code, utsushi_audio::EXIT_DECODER_STUCK);
                break;
            }
            Some(Event::Message(Message::Hello { .. })) => {}
            other => panic!("sortie du fils bloqué attendue, reçu {other:?}"),
        }
    }
    assert_eq!(child.exit_code(), Some(utsushi_audio::EXIT_DECODER_STUCK));
    assert!(started.elapsed() >= Duration::from_millis(1_900), "{:?}", started.elapsed());
}

#[test]
fn cs2_rejet_version_bornes_et_nan_inf() {
    let staged = StagedExe::stage_audio("cs2");
    let media = TempFile::create("son-cs2", b"ZZ-TEST-CS2");

    // 1. Version IPC != 4 -> rejet au Hello.
    {
        let (mut child, _reader, _expected) = spawn_audio(staged.path(), &["--test-fault", "bad-version"]);
        match child.next_event(WAIT) {
            Some(Event::Failed(Failure::Ipc(_))) => {}
            other => panic!("Failure::Ipc attendu pour bad-version, reçu {other:?}"),
        }
        assert!(!child.is_running());
    }

    // 2. sample_rate hors bornes, channels > 8, taille tampon > 4 Mio -> rejet sur AudioRingInit.
    for fault in ["bad-rate", "bad-channels", "bad-ring-size"] {
        let (mut child, _reader, _expected) = spawn_audio(staged.path(), &["--test-fault", fault]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        match child.next_event(WAIT) {
            Some(Event::Failed(Failure::Ipc(_))) => {}
            other => panic!("Failure::Ipc attendu pour {fault}, reçu {other:?}"),
        }
        assert!(!child.is_running(), "fils fautif {fault} doit être arrêté");
    }

    // 3. Section fournie par le fils (SEC_RESERVE non engagée) -> rejetée par `accept_init` (jamais mappée).
    {
        let (mut child, mut reader, expected_handle) = spawn_audio(staged.path(), &["--test-fault", "rogue-section"]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        let ring_init = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(r))) => r,
            other => panic!("AudioRingInit attendu pour rogue-section, reçu {other:?}"),
        };
        let err = reader.accept_init(&ring_init, expected_handle);
        assert!(
            matches!(err, Err(RingError::UntrustedHandle)),
            "une section créée par le fils doit être refusée avec UntrustedHandle, reçu {err:?}"
        );
        drop(reader);
        child.stop();
        assert!(!child.is_running());
    }

    // 4. NaN et Inf dans le tampon PCM -> rejeté, jamais propagé, fils arrêté.
    for fault in ["nan", "inf"] {
        let (mut child, mut reader, expected_handle) = spawn_audio(staged.path(), &["--test-fault", fault]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        let ring_init = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(r))) => r,
            other => panic!("AudioRingInit attendu pour {fault}, reçu {other:?}"),
        };
        reader.accept_init(&ring_init, expected_handle).expect("accept_init");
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

    // 5. Le principal reste utilisable : un fils sain fonctionne juste après.
    let (mut healthy, _reader, _expected) = spawn_audio(staged.path(), &[]);
    assert_eq!(healthy.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
    healthy.stop();
}

#[test]
fn cs2_rafale_blocs_audio_coupee_et_liberation_inconnue_refusee() {
    let staged = StagedExe::stage_audio("cs2-flood");
    let media = TempFile::create("son-cs2-flood", b"ZZ-TEST-FLOOD");

    // 1. Rafale de 256 AudioBlockReady sans attendre AudioBlockRelease : la file de réception bornée
    //    coupe le fils avant épuisement mémoire (ou Session::receive coupe au-delà de MAX_AUDIO_PENDING_BLOCKS).
    {
        let (mut child, _reader, _expected) = spawn_audio(staged.path(), &["--test-fault", "flood-blocks"]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        // Laisse le temps à la rafale d'atteindre la borne de réception avant la validation de séquence.
        std::thread::sleep(Duration::from_millis(150));
        let mut failure = None;
        for _ in 0..32 {
            match child.next_event(WAIT) {
                Some(Event::Failed(f)) => {
                    failure = Some(f);
                    break;
                }
                Some(Event::Message(_)) => {}
                None => break,
            }
        }
        assert!(
            matches!(failure, Some(Failure::Ipc(IpcError::ReceiveQueueFull | IpcError::AudioQueueFull))),
            "coupure ReceiveQueueFull ou AudioQueueFull attendue, reçu {failure:?}"
        );
        assert!(!child.is_running(), "le fils auteur de la rafale doit être arrêté");
    }

    // 2. Libération d'un bloc inconnu ou déjà libéré via `Child::send` -> refusée côté principal.
    {
        let (mut child, mut reader, expected_handle) = spawn_audio(staged.path(), &["--test-synth"]);
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        let ro = File::open(&media.path).expect("RO");
        child.open(&ro, 1, 0).expect("Open");
        let ring_init = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(r))) => r,
            other => panic!("AudioRingInit attendu, reçu {other:?}"),
        };
        reader.accept_init(&ring_init, expected_handle).expect("accept_init");

        // Bloc inconnu avant même le premier AudioBlockReady.
        let unknown = child.send(Message::AudioBlockRelease { epoch: 1, offset_bytes: 0, frames: 960 });
        assert!(
            matches!(unknown, Err(SendError::Refused(IpcError::AudioBlockNotPending { offset_bytes: 0, frames: 960 }))),
            "libération inconnue doit être refusée, reçu {unknown:?}"
        );

        let (offset_bytes, frames) = match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { offset_bytes, frames, .. })) => (offset_bytes, frames),
            other => panic!("AudioBlockReady attendu, reçu {other:?}"),
        };
        child.send(Message::AudioBlockRelease { epoch: 1, offset_bytes, frames }).expect("première libération");
        let dup = child.send(Message::AudioBlockRelease { epoch: 1, offset_bytes, frames });
        assert!(
            matches!(dup, Err(SendError::Refused(IpcError::AudioBlockNotPending { .. }))),
            "double libération doit être refusée, reçu {dup:?}"
        );
        child.stop();
    }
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
    let udp_port = udp.local_addr().unwrap().port();
    // Témoin positif UDP : prouve que le socket témoin reçoit bien un datagramme hors AppContainer.
    {
        udp.set_read_timeout(Some(Duration::from_millis(500))).expect("UDP timeout");
        let sender = UdpSocket::bind("127.0.0.1:0").expect("UDP sender");
        sender.send_to(b"ctrl", ("127.0.0.1", udp_port)).expect("UDP ctrl send");
        let mut ctrl = [0u8; 16];
        let (n, _) = udp.recv_from(&mut ctrl).expect("le témoin UDP doit recevoir le datagramme contrôle");
        assert_eq!(&ctrl[..n], b"ctrl");
    }
    udp.set_read_timeout(Some(Duration::from_millis(200))).expect("UDP read timeout");

    let secret_str = secret.path.to_str().unwrap().to_string();
    let tcp_str = tcp_port.to_string();
    let udp_str = udp_port.to_string();
    let pid_str = std::process::id().to_string();

    let (mut child, _reader, _expected) =
        spawn_audio(staged.path(), &["--test-probe-confinement", &secret_str, &tcp_str, &udp_str, &pid_str]);

    // Vérification noyau du jeton AppContainer (CS3).
    let token = child.inspect_token().expect("inspect_token");
    assert!(token.is_app_container, "TokenIsAppContainer doit valoir 1");
    assert_eq!(token.capability_count, 0, "CapabilityCount doit valoir 0");
    assert!(child.matches_profile(&AppContainerProfile::AUDIO).expect("matches_profile"));

    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
    let ro = File::open(&media.path).expect("ouverture RO");
    child.open(&ro, 1, 0).expect("Open RO");

    // Si toutes les opérations hostiles ont été refusées par Windows avec les codes précis attendus,
    // le fils envoie Error::NotSupported (Failure::Reported).
    match child.next_event(WAIT) {
        Some(Event::Failed(Failure::Reported(utsushi_ipc::ErrorCode::NotSupported))) => {}
        other => panic!("sonde confinement CS3 échouée : reçu {other:?}"),
    }
    child.stop();

    // Confirme qu'aucune connexion TCP ni aucun datagramme UDP n'est parvenu au principal.
    let tcp_err = tcp.accept().expect_err("le fils confiné ne doit pas pouvoir ouvrir de connexion TCP locale");
    assert_eq!(
        tcp_err.kind(),
        ErrorKind::WouldBlock,
        "tcp.accept() non bloquant doit expirer avec WouldBlock, reçu {tcp_err:?}"
    );
    let mut udp_buf = [0u8; 32];
    let udp_err = udp.recv_from(&mut udp_buf).expect_err("le fils confiné ne doit pas pouvoir envoyer d'UDP local");
    assert!(
        matches!(udp_err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
        "udp.recv_from() doit expirer avec WouldBlock ou TimedOut, reçu {udp_err:?}"
    );

    // Confirme qu'aucun repli hors AppContainer n'est toléré : un lancement direct échoue avec code 4.
    let status = Command::new(env!("CARGO_BIN_EXE_utsushi-audio")).status().expect("lancement direct");
    assert_eq!(status.code(), Some(4), "lancement hors AppContainer doit refuser avec code 4 (aucun repli)");
}

#[test]
fn parseur_table_reseau_non_aligne_et_borne() {
    use windows::Win32::NetworkManagement::IpHelper::MIB_UDPROW_OWNER_PID;

    let rows_offset = std::mem::offset_of!(MIB_UDPTABLE_OWNER_PID, table);
    let row_size = std::mem::size_of::<MIB_UDPROW_OWNER_PID>();
    // Préfixe d'1 octet pour forcer un pointeur non aligné sur u32, et dwNumEntries volontairement surdimensionné.
    let mut raw = vec![0u8; 1 + rows_offset + row_size];
    let slice = &mut raw[1..];
    slice[..4].copy_from_slice(&999u32.to_ne_bytes());
    let row = MIB_UDPROW_OWNER_PID { dwLocalAddr: 0, dwLocalPort: 0, dwOwningPid: 4242 };
    // SAFETY : écriture non alignée d'une ligne valide dans `slice[rows_offset..rows_offset + row_size]`.
    unsafe {
        std::ptr::write_unaligned(slice.as_mut_ptr().add(rows_offset).cast::<MIB_UDPROW_OWNER_PID>(), row);
    }

    assert_eq!(count_rows_for_pid::<MIB_UDPROW_OWNER_PID>(slice, rows_offset, 4242), 1);
    assert_eq!(count_rows_for_pid::<MIB_UDPROW_OWNER_PID>(slice, rows_offset, 9999), 0);
    // Tampon trop court pour contenir la ligne : borné à 0 sans lecture hors limites.
    assert_eq!(count_rows_for_pid::<MIB_UDPROW_OWNER_PID>(&slice[..rows_offset + row_size - 1], rows_offset, 4242), 0);
}

#[test]
fn lanceur_refuse_ring_handle_dans_spec_args() {
    let staged = StagedExe::stage_audio("dup-args");
    let reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("création section PCM");
    for bad_args in [
        vec!["--ring-handle".to_string(), "42".to_string()],
        vec!["--ring-bytes".to_string(), "65536".to_string()],
        vec!["--ring-handle=42".to_string()],
        vec!["--ring-bytes=65536".to_string()],
    ] {
        let spec = ChildSpec {
            exe: staged.path().to_path_buf(),
            args: bad_args.clone(),
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
        };
        let res = supervisor().spawn_with_section(
            &spec,
            Peer::Audio,
            reader.section_handle(),
            reader.capacity_bytes(),
            Timeouts::default(),
        );
        assert_eq!(
            res.err(),
            Some(SpawnError::ReservedArgument),
            "le lanceur doit refuser {bad_args:?} dans spec.args"
        );
    }
}

/// GIVEN une poignee non disque (tube OS duplex) passee au fils audio dans Open
/// WHEN le fils audio demarre
/// THEN il la refuse proprement (`ErrorCode::OpenFailed`) sans lire sur le tube.
#[test]
fn given_non_disk_handle_when_audio_child_starts_then_refused_cleanly_without_read() {
    let staged = StagedExe::stage_audio("non-disk");
    let (mut child, _reader, _expected_handle) = spawn_audio(staged.path(), &[]);
    let (parent_end, child_end) = utsushi_process::create_duplex_pipe().expect("paire de tubes OS");

    match child.next_event(WAIT) {
        Some(Event::Message(Message::Hello { role: Role::Audio })) => {}
        other => panic!("Hello(Audio) attendu, recu {other:?}"),
    }

    child.open_pipe_duplex(&child_end, 1, 0).expect("envoi Open avec poignee de tube non disque");
    drop(child_end);

    match child.next_event(WAIT) {
        Some(Event::Failed(Failure::Reported(utsushi_ipc::ErrorCode::OpenFailed))) => {}
        other => panic!("refus propre OpenFailed attendu, recu {other:?}"),
    }
    child.stop();
    drop(parent_end);
}
