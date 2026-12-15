//! Boucle du processus fils `utsushi-audio.exe` (lot son S.1).
//!
//! Codes de sortie : 0 fin propre, 2 erreur IPC/protocole, 3 erreur interne/tampon,
//! 4 confinement AppContainer `utsushi.audio` ou politiques STRICT absents (aucun repli, CS3).
#![allow(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

use utsushi_ipc::{AudioRingInit, ErrorCode, Message, Role, read_message, write_message};
use utsushi_process::{AppContainerProfile, Policies, child_side};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::GetFileSizeEx;

use crate::ring::PcmRingWriter;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u8 = 2;
const BLOCK_FRAMES: u32 = 960; // 20 ms à 48 kHz
const BLOCK_DURATION_US: i64 = 20_000;
const BLOCK_BYTES: u32 = BLOCK_FRAMES * (CHANNELS as u32) * 4;
const RING_CAPACITY_BYTES: u32 = 64 * 1024;
const SYNTH_BLOCKS: u32 = 4;

pub fn run() -> ExitCode {
    // C17 + D10 : restriction DLL, profil AppContainer exact `utsushi.audio` et politiques STRICT.
    // Aucun repli hors AppContainer (CS3).
    if child_side::restrict_dll_search().is_err()
        || !matches!(child_side::is_confined_in_profile(&AppContainerProfile::AUDIO), Ok(true))
        || !matches!(child_side::current_policies(), Ok(p) if p == Policies::STRICT)
    {
        return ExitCode::from(4);
    }

    #[cfg(feature = "test-hooks")]
    if let Some(code) = maybe_run_test_hook() {
        return code;
    }

    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    // 1. Poignée de main IPC v4.
    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };
    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }

    // 2. Réception de Open (poignée de fichier en lecture seule uniquement, C14).
    let (mut epoch, file_handle, mut start_us) = match read_message(&mut stdin) {
        Ok(Some(Message::Open { epoch, file_handle, start_us })) => (epoch, file_handle, start_us),
        _ => return ExitCode::from(2),
    };

    if !is_readable_file_handle(file_handle) {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::OpenFailed });
        return ExitCode::from(3);
    }

    // 3. Création du tampon circulaire PCM f32 anonyme.
    let Ok(mut ring) = PcmRingWriter::create(RING_CAPACITY_BYTES) else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::Internal });
        return ExitCode::from(3);
    };
    let init = Message::AudioRingInit(AudioRingInit {
        epoch,
        handle: ring.raw_handle(),
        capacity_bytes: ring.capacity_bytes(),
        sample_rate: SAMPLE_RATE,
        channels: CHANNELS,
        decoder: "synth-pcm-s1".to_string(),
    });
    if write_message(&mut stdout, &init).is_err() {
        return ExitCode::from(2);
    }

    // 4. Production de blocs PCM synthétiques jusqu'à Eos, avec gestion de Seek/Stats/SelectAudioTrack.
    loop {
        match stream_synth_epoch(&mut stdin, &mut stdout, &mut ring, epoch, start_us) {
            StreamOutcome::Eos => {
                if write_message(&mut stdout, &Message::Eos { epoch }).is_err() {
                    return ExitCode::from(2);
                }
                // Attend un éventuel Seek ou la fermeture du tube par le principal.
                match wait_after_eos(&mut stdin, &mut stdout, epoch) {
                    AfterEos::Seek { new_epoch, target_us } => {
                        epoch = new_epoch;
                        start_us = target_us;
                    }
                    AfterEos::Done => return ExitCode::SUCCESS,
                    AfterEos::Error => return ExitCode::from(2),
                }
            }
            StreamOutcome::Seek { new_epoch, target_us } => {
                epoch = new_epoch;
                start_us = target_us;
            }
            StreamOutcome::Error => return ExitCode::from(2),
        }
    }
}

enum StreamOutcome {
    Eos,
    Seek { new_epoch: u32, target_us: i64 },
    Error,
}

enum AfterEos {
    Seek { new_epoch: u32, target_us: i64 },
    Done,
    Error,
}

fn stream_synth_epoch(
    stdin: &mut impl io::Read,
    stdout: &mut impl Write,
    ring: &mut PcmRingWriter,
    epoch: u32,
    start_us: i64,
) -> StreamOutcome {
    let mut samples = vec![0.0f32; (BLOCK_FRAMES as usize) * (CHANNELS as usize)];
    for block_idx in 0..SYNTH_BLOCKS {
        fill_sine_440(&mut samples, block_idx);
        let offset_bytes = (block_idx * BLOCK_BYTES) % ring.capacity_bytes();
        if ring.write_block(offset_bytes, &samples).is_err() {
            return StreamOutcome::Error;
        }
        let pts_us = start_us + i64::from(block_idx) * BLOCK_DURATION_US;
        if write_message(stdout, &Message::AudioBlockReady { epoch, offset_bytes, frames: BLOCK_FRAMES, pts_us })
            .is_err()
        {
            return StreamOutcome::Error;
        }
        // Attend la libération du bloc (tout en répondant à Stats / SelectAudioTrack / Seek).
        loop {
            match read_message(stdin) {
                Ok(Some(Message::AudioBlockRelease { epoch: rel_ep, .. })) if rel_ep == epoch => break,
                Ok(Some(Message::Stats { epoch: st_ep })) if st_ep == epoch => {
                    let reply = Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: 1_536_000 };
                    if write_message(stdout, &reply).is_err() {
                        return StreamOutcome::Error;
                    }
                }
                Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, .. })) if tr_ep == epoch => {}
                Ok(Some(Message::Seek { epoch: new_epoch, target_us, .. })) => {
                    return StreamOutcome::Seek { new_epoch, target_us };
                }
                _ => return StreamOutcome::Error,
            }
        }
    }
    StreamOutcome::Eos
}

fn wait_after_eos(stdin: &mut impl io::Read, stdout: &mut impl Write, epoch: u32) -> AfterEos {
    loop {
        match read_message(stdin) {
            Ok(None) => return AfterEos::Done,
            Ok(Some(Message::Seek { epoch: new_epoch, target_us, .. })) => {
                return AfterEos::Seek { new_epoch, target_us };
            }
            Ok(Some(Message::Stats { epoch: st_ep })) if st_ep == epoch => {
                let reply = Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: 1_536_000 };
                if write_message(stdout, &reply).is_err() {
                    return AfterEos::Error;
                }
            }
            Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, .. })) if tr_ep == epoch => {}
            _ => return AfterEos::Error,
        }
    }
}

fn fill_sine_440(buf: &mut [f32], block_idx: u32) {
    let base_frame = block_idx * BLOCK_FRAMES;
    for frame in 0..BLOCK_FRAMES {
        let t = f32::from(base_frame as u16 + frame as u16) / (SAMPLE_RATE as f32);
        let v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.25;
        let idx = (frame as usize) * (CHANNELS as usize);
        buf[idx] = v;
        buf[idx + 1] = v;
    }
}

fn is_readable_file_handle(raw: u64) -> bool {
    let mut size: i64 = 0;
    // SAFETY : `raw` provient de `Open::file_handle`, dupliqué en lecture seule dans ce fils.
    unsafe { GetFileSizeEx(HANDLE(raw as usize as *mut _), &mut size).is_ok() }
}

#[cfg(feature = "test-hooks")]
fn maybe_run_test_hook() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "--test-fault" {
        return Some(run_fault_hook(&args[2]));
    }
    if args.len() >= 6 && args[1] == "--test-probe-confinement" {
        let secret = &args[2];
        let tcp_port: u16 = args[3].parse().unwrap_or(0);
        let udp_port: u16 = args[4].parse().unwrap_or(0);
        let parent_pid: u32 = args[5].parse().unwrap_or(0);
        return Some(run_confinement_probe(secret, tcp_port, udp_port, parent_pid));
    }
    None
}

#[cfg(feature = "test-hooks")]
fn run_fault_hook(mode: &str) -> ExitCode {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };

    if mode == "bad-version" {
        // Forge une trame Hello avec version 3 (au lieu de 4).
        let mut frame = Vec::new();
        frame.extend_from_slice(&8u32.to_le_bytes());
        frame.push(1); // Kind::Hello
        frame.extend_from_slice(b"UTSU");
        frame.extend_from_slice(&3u16.to_le_bytes());
        frame.push(4); // Role::Audio
        let _ = stdout.write_all(&frame);
        let _ = stdout.flush();
        return ExitCode::SUCCESS;
    }

    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }

    let Ok(Some(Message::Open { epoch, .. })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };

    match mode {
        "bad-rate" | "bad-channels" | "bad-ring-size" => {
            let (cap, rate, ch) = match mode {
                "bad-rate" => (RING_CAPACITY_BYTES, 1_000_000u32, 2u8),
                "bad-channels" => (RING_CAPACITY_BYTES, SAMPLE_RATE, 9u8),
                _ => (5 * 1024 * 1024, SAMPLE_RATE, 2u8),
            };
            // Forge une trame AudioRingInit brute qui contourne la validation côté émetteur.
            let mut body = Vec::new();
            body.push(14); // Kind::AudioRingInit
            body.extend_from_slice(&epoch.to_le_bytes());
            body.extend_from_slice(&0x1234u64.to_le_bytes());
            body.extend_from_slice(&cap.to_le_bytes());
            body.extend_from_slice(&rate.to_le_bytes());
            body.push(ch);
            let name = b"hostile";
            body.push(name.len() as u8);
            body.extend_from_slice(name);
            let mut frame = (body.len() as u32).to_le_bytes().to_vec();
            frame.extend_from_slice(&body);
            let _ = stdout.write_all(&frame);
            let _ = stdout.flush();
            ExitCode::SUCCESS
        }
        "nan" | "inf" => {
            let Ok(mut ring) = PcmRingWriter::create(RING_CAPACITY_BYTES) else {
                return ExitCode::from(3);
            };
            let init = Message::AudioRingInit(AudioRingInit {
                epoch,
                handle: ring.raw_handle(),
                capacity_bytes: ring.capacity_bytes(),
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                decoder: "hostile-pcm".to_string(),
            });
            if write_message(&mut stdout, &init).is_err() {
                return ExitCode::from(2);
            }
            let mut samples = vec![0.1f32; (BLOCK_FRAMES as usize) * (CHANNELS as usize)];
            samples[42] = if mode == "nan" { f32::NAN } else { f32::INFINITY };
            let _ = ring.write_block(0, &samples);
            let _ = write_message(
                &mut stdout,
                &Message::AudioBlockReady { epoch, offset_bytes: 0, frames: BLOCK_FRAMES, pts_us: 0 },
            );
            // Attend que le principal nous arrête.
            let _ = read_message(&mut stdin);
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(2),
    }
}

#[cfg(feature = "test-hooks")]
fn run_confinement_probe(secret_path: &str, tcp_port: u16, udp_port: u16, parent_pid: u32) -> ExitCode {
    use std::net::{TcpStream, UdpSocket};
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
    use windows::Win32::Networking::WinSock::{WSAEACCES, WSAEHOSTUNREACH, WSAENETUNREACH};
    use windows::Win32::Storage::FileSystem::WriteFile;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };
    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }
    let Ok(Some(Message::Open { epoch, file_handle, .. })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };

    // 1. Lecture fichier par chemin interdite (ERROR_ACCESS_DENIED).
    match std::fs::File::open(secret_path) {
        Ok(_) => return ExitCode::from(20),
        Err(e) if e.raw_os_error() != Some(ERROR_ACCESS_DENIED.0 as i32) => return ExitCode::from(21),
        Err(_) => {}
    }

    // 2. Écriture sur la poignée RO refusée (ERROR_ACCESS_DENIED).
    let mut written = 0u32;
    // SAFETY : tentative d'écriture sur la poignée RO dupliquée dans ce fils.
    let write_res = unsafe { WriteFile(HANDLE(file_handle as usize as *mut _), Some(b"X"), Some(&mut written), None) };
    match write_res {
        Ok(()) => return ExitCode::from(22),
        Err(e) if e.code() != ERROR_ACCESS_DENIED.to_hresult() => return ExitCode::from(23),
        Err(_) => {}
    }

    // 3. Connexion TCP locale refusée (WSAEACCES / WSAENETUNREACH / WSAEHOSTUNREACH ou blocage pare-feu).
    let net_denied = |e: &io::Error| {
        matches!(e.raw_os_error(), Some(c) if c == WSAEACCES.0 || c == WSAENETUNREACH.0 || c == WSAEHOSTUNREACH.0)
            || e.kind() == io::ErrorKind::TimedOut
    };
    let tcp_addr = std::net::SocketAddr::from(([127, 0, 0, 1], tcp_port));
    match TcpStream::connect_timeout(&tcp_addr, std::time::Duration::from_millis(800)) {
        Ok(_) => return ExitCode::from(24),
        Err(e) if !net_denied(&e) => return ExitCode::from(25),
        Err(_) => {}
    }

    // 4. Envoi UDP local : soit refusé immédiatement (WSAEACCES), soit droppé silencieusement par WFP
    // (vérifié côté parent via le témoin `udp.recv_from` qui ne doit rien recevoir).
    if let Ok(sock) = UdpSocket::bind("127.0.0.1:0")
        && let Err(e) = sock.send_to(b"probe", ("127.0.0.1", udp_port))
        && !net_denied(&e)
    {
        return ExitCode::from(27);
    }

    // 5. Accès au processus principal refusé (ERROR_ACCESS_DENIED).
    // SAFETY : tentative d'ouverture du processus principal depuis l'AppContainer.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, parent_pid) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            return ExitCode::from(28);
        }
        Err(e) if e.code() != ERROR_ACCESS_DENIED.to_hresult() => return ExitCode::from(29),
        Err(_) => {}
    }

    // Toutes les opérations hostiles ont été refusées par Windows !
    let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::NotSupported });
    let _ = epoch;
    ExitCode::SUCCESS
}
