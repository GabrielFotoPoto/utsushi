//! Boucle du processus fils `utsushi-audio.exe` (lot son S.1).
//!
//! Codes de sortie : 0 fin propre, 2 erreur IPC/protocole, 3 erreur interne/tampon,
//! 5 décodeur du système bloqué ([`crate::EXIT_DECODER_STUCK`]),
//! 4 confinement AppContainer `utsushi.audio` ou politiques STRICT absents (aucun repli, CS3) ; sur macOS, profil
//! Seatbelt audio refusé.
#![allow(unsafe_code)]

use std::fs::File;
use std::io::{self, Write};
#[cfg(windows)]
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::process::ExitCode;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(windows)]
use utsushi_ipc::limits::MAX_AUDIO_RING_BYTES;
use utsushi_ipc::{AudioRingInit, ErrorCode, Message, Role, read_message, write_message};
#[cfg(windows)]
use utsushi_process::{AppContainerProfile, Policies, child_side};
#[cfg(windows)]
use windows::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
#[cfg(windows)]
use windows::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};

use crate::decode::AudioDecoderSession;
use crate::ring::PcmRingWriter;

#[cfg(all(windows, feature = "test-hooks"))]
const SAMPLE_RATE: u32 = 48_000;
#[cfg(all(windows, feature = "test-hooks"))]
const CHANNELS: u8 = 2;
#[cfg(all(windows, feature = "test-hooks"))]
const BLOCK_FRAMES: u32 = 960; // 20 ms à 48 kHz
#[cfg(all(windows, feature = "test-hooks"))]
const BLOCK_DURATION_US: i64 = 20_000;
#[cfg(all(windows, feature = "test-hooks"))]
const BLOCK_BYTES: u32 = BLOCK_FRAMES * (CHANNELS as u32) * 4;
#[cfg(all(windows, feature = "test-hooks"))]
const SYNTH_BLOCKS: u32 = 4;

#[cfg(windows)]
fn parse_ring_args_from<'a>(args: impl IntoIterator<Item = &'a str>) -> Option<(u64, u32)> {
    let mut ring_handle: Option<u64> = None;
    let mut ring_bytes: Option<u32> = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--ring-handle" {
            if ring_handle.is_some() {
                return None;
            }
            ring_handle = Some(it.next()?.parse().ok()?);
        } else if arg.starts_with("--ring-handle=") {
            return None;
        } else if arg == "--ring-bytes" {
            if ring_bytes.is_some() {
                return None;
            }
            ring_bytes = Some(it.next()?.parse().ok()?);
        } else if arg.starts_with("--ring-bytes=") {
            return None;
        }
    }
    Some((ring_handle?, ring_bytes?))
}

#[cfg(windows)]
fn parse_ring_args() -> Option<(u64, u32)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_ring_args_from(args.iter().map(String::as_str))
}

#[cfg(windows)]
fn take_inherited_ring_args() -> Option<(OwnedHandle, u32)> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    let (raw, bytes) = parse_ring_args()?;
    if raw == 0 || raw > 0xFFFF_FFFE || bytes == 0 || bytes > MAX_AUDIO_RING_BYTES || !bytes.is_multiple_of(4) {
        return None;
    }
    let handle = HANDLE(raw as usize as *mut _);
    // Vérifie avant toute prise de possession que la poignée est ouverte, héritée (`HANDLE_FLAG_INHERIT`,
    // donc issue de la `HANDLE_LIST` du principal qui ne contient que stdin, stdout et cette section)
    // et qu'il s'agit bien d'un objet Section mappable en `FILE_MAP_WRITE` de la taille attendue.
    let mut flags = 0u32;
    // SAFETY : lecture des drapeaux sans transférer la propriété ni fermer la poignée.
    if unsafe { GetHandleInformation(handle, &mut flags) }.is_err() || (flags & HANDLE_FLAG_INHERIT.0) == 0 {
        return None;
    }
    // SAFETY : teste le mappage en écriture sur une poignée ouverte ; échoue sur tout objet non-Section
    // (ex. tube stdin/stdout, fichier, événement) sans jamais fermer la poignée.
    let probe_view = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, bytes as usize) };
    if probe_view.Value.is_null() {
        return None;
    }
    // SAFETY : `probe_view` provient du `MapViewOfFile` réussi ci-dessus.
    unsafe {
        let _ = UnmapViewOfFile(probe_view);
    }
    if TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    // SAFETY : la poignée est ouverte, héritée via la `HANDLE_LIST` du principal (`Supervisor::spawn_with_section`),
    // vérifiée comme objet Section mappable en écriture, unique (doublons `--ring-handle` refusés côté lanceur
    // et côté fils), et `TAKEN` garantit qu'un seul `OwnedHandle` en prend possession dans le processus.
    let owned = unsafe { OwnedHandle::from_raw_handle(raw as usize as *mut _) };
    Some((owned, bytes))
}

fn has_measure_arg() -> bool {
    std::env::args().skip(1).any(|arg| arg == "--measure")
}

/// Sur macOS : le profil Seatbelt audio d'abord, puis le tampon et le fichier, reçus par le canal du principal.
#[cfg(target_os = "macos")]
pub fn run() -> ExitCode {
    use utsushi_process::ChildRole;
    use utsushi_process::child_side::{EXIT_NOT_CONFINED, confine};

    let is_measure = has_measure_arg();
    if is_measure {
        // Priorite basse avant le confinement Seatbelt (qui peut refuser setpriority) ; un echec reste sans consequence.
        // SAFETY : abaisse la priorite du processus courant uniquement (`who = 0`, `prio = 10`).
        unsafe {
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
    }
    let Ok(channel) = confine(ChildRole::Audio) else {
        return ExitCode::from(EXIT_NOT_CONFINED);
    };
    if is_measure {
        return serve_measure(|handle| channel.take_announced_file(handle).ok());
    }
    let Ok(ring) = channel.take_ring() else {
        return ExitCode::from(3);
    };
    serve(|handle| channel.take_announced_file(handle).ok(), || PcmRingWriter::from_received(ring).ok())
}

#[cfg(windows)]
pub fn run() -> ExitCode {
    // C17 + D10 : restriction DLL, profil AppContainer exact `utsushi.audio` et politiques STRICT.
    // Aucun repli hors AppContainer (CS3).
    if child_side::restrict_dll_search().is_err()
        || !matches!(child_side::is_confined_in_profile(&AppContainerProfile::AUDIO), Ok(true))
        || !matches!(child_side::current_policies(), Ok(p) if p == Policies::STRICT)
    {
        return ExitCode::from(4);
    }

    #[cfg(all(windows, feature = "test-hooks"))]
    if let Some(code) = maybe_run_test_hook() {
        return code;
    }

    if has_measure_arg() {
        return serve_measure(|file_handle| child_side::take_handed_file(file_handle).ok());
    }

    serve(
        // Point de verite unique : refuse 0, usize::MAX, stdin/stdout/stderr, objets non disque et toute seconde prise.
        |file_handle| child_side::take_handed_file(file_handle).ok(),
        || {
            let (ring_handle, ring_bytes) = take_inherited_ring_args()?;
            PcmRingWriter::from_inherited(ring_handle, ring_bytes).ok()
        },
    )
}

/// Mode mesure de volume (#7) : aucun tampon PCM partagé, poignée en lecture seule, un seul message `AudioLoudness`.
fn serve_measure(take_file: impl FnOnce(u64) -> Option<File>) -> ExitCode {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };
    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }

    let Ok(Some(Message::MeasureAudio { epoch, file_handle, track_id })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };

    let Some(file) = take_file(file_handle) else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::OpenFailed });
        return ExitCode::from(3);
    };

    #[cfg(windows)]
    crate::watchdog::arm();

    let wanted_track = (track_id != 0).then_some(track_id);
    match crate::measure::measure_file(file, wanted_track) {
        Ok(Some(measure)) => {
            let reply = Message::AudioLoudness {
                epoch,
                integrated_lufs: measure.integrated_lufs,
                true_peak_dbtp: measure.true_peak_dbtp,
            };
            if write_message(&mut stdout, &reply).is_err() {
                return ExitCode::from(2);
            }
            ExitCode::SUCCESS
        }
        Ok(None) => {
            let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::NotSupported });
            ExitCode::SUCCESS
        }
        Err(code) => {
            let _ = write_message(&mut stdout, &Message::Error { code });
            ExitCode::from(3)
        }
    }
}

/// Dialogue avec le principal, une fois confiné : `take_file` rend le fichier annoncé par `Open`, `take_ring` le tampon
/// PCM accordé par le principal.
fn serve(take_file: impl FnOnce(u64) -> Option<File>, take_ring: impl FnOnce() -> Option<PcmRingWriter>) -> ExitCode {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    // 1. Poignée de main IPC (version exacte, voir `PROTOCOL_VERSION`).
    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };
    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }

    // 2. Réception de Open (piste par défaut) ou d'OpenAudio (piste désignée) : poignée de fichier en lecture seule
    // uniquement (C14). La piste est connue avant l'ouverture du décodeur : jamais de piste par défaut ouverte à tort.
    let (mut epoch, file_handle, start_us, wanted_track) = match read_message(&mut stdin) {
        Ok(Some(Message::Open { epoch, file_handle, start_us })) => (epoch, file_handle, start_us, None),
        Ok(Some(Message::OpenAudio { epoch, file_handle, start_us, track_id })) => {
            (epoch, file_handle, start_us, Some(track_id))
        }
        _ => return ExitCode::from(2),
    };

    let Some(file) = take_file(file_handle) else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::OpenFailed });
        return ExitCode::from(3);
    };

    // 3. Mappage en écriture de la section PCM anonyme créée et accordée par le principal.
    let Some(mut ring) = take_ring() else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::Internal });
        return ExitCode::from(3);
    };

    // Le décodeur AAC de Windows peut ne jamais rendre la main, dès l'ouverture.
    #[cfg(windows)]
    crate::watchdog::arm();

    // 4. Ouverture du décodeur réel (Symphonia FLAC/Vorbis/WAV/MP3 ou AAC du système) sur la poignée RO.
    let mut session = match AudioDecoderSession::open_track(file, start_us, wanted_track) {
        Ok(s) => s,
        Err(code) => {
            let _ = write_message(&mut stdout, &Message::Error { code });
            return ExitCode::from(3);
        }
    };

    let init = Message::AudioRingInit(AudioRingInit {
        epoch,
        handle: ring.raw_handle(),
        capacity_bytes: ring.capacity_bytes(),
        sample_rate: session.sample_rate(),
        channels: session.channels(),
        decoder: session.decoder_name().to_string(),
    });
    if write_message(&mut stdout, &init).is_err() {
        return ExitCode::from(2);
    }

    // 5. Production des blocs PCM décodés jusqu'à Eos, avec gestion de Seek/Stats/SelectAudioTrack.
    loop {
        match stream_decoded_epoch(&mut stdin, &mut stdout, &mut ring, &mut session, epoch) {
            StreamOutcome::Eos => {
                if write_message(&mut stdout, &Message::Eos { epoch }).is_err() {
                    return ExitCode::from(2);
                }
                let bitrate_bps = session.bitrate_bps();
                match wait_after_eos(&mut stdin, &mut stdout, epoch, bitrate_bps, Some(&mut session)) {
                    // La nouvelle piste est lue à la suite, à la même époque : le principal saute s'il le veut.
                    AfterEos::Switched => {}
                    AfterEos::Seek { new_epoch, target_us } => {
                        if let Err(code) = session.seek(target_us) {
                            let _ = write_message(&mut stdout, &Message::Error { code });
                            return ExitCode::from(3);
                        }
                        epoch = new_epoch;
                    }
                    AfterEos::Done => return ExitCode::SUCCESS,
                    AfterEos::Error => return ExitCode::from(2),
                }
            }
            StreamOutcome::Seek { new_epoch, target_us } => {
                if let Err(code) = session.seek(target_us) {
                    let _ = write_message(&mut stdout, &Message::Error { code });
                    return ExitCode::from(3);
                }
                epoch = new_epoch;
            }
            StreamOutcome::DecodeError(code) => {
                let _ = write_message(&mut stdout, &Message::Error { code });
                return ExitCode::from(3);
            }
            StreamOutcome::Error => return ExitCode::from(2),
        }
    }
}

enum StreamOutcome {
    Eos,
    Seek { new_epoch: u32, target_us: i64 },
    DecodeError(ErrorCode),
    Error,
}

enum AfterEos {
    Switched,
    Seek { new_epoch: u32, target_us: i64 },
    Done,
    Error,
}

fn stream_decoded_epoch(
    stdin: &mut impl io::Read,
    stdout: &mut impl Write,
    ring: &mut PcmRingWriter,
    session: &mut AudioDecoderSession,
    epoch: u32,
) -> StreamOutcome {
    let mut samples = Vec::new();
    let mut write_cursor: u32 = 0;

    loop {
        let next = match session.next_block(&mut samples) {
            Ok(Some(b)) => b,
            Ok(None) => return StreamOutcome::Eos,
            Err(code) => return StreamOutcome::DecodeError(code),
        };
        let (frames, pts_us) = next;
        let block_bytes = match u32::try_from(samples.len().saturating_mul(4)) {
            Ok(b) if b <= ring.capacity_bytes() => b,
            _ => return StreamOutcome::DecodeError(ErrorCode::LimitExceeded),
        };
        if write_cursor.saturating_add(block_bytes) > ring.capacity_bytes() {
            write_cursor = 0;
        }
        let offset_bytes = write_cursor;
        write_cursor = write_cursor.saturating_add(block_bytes) % ring.capacity_bytes();

        if ring.write_block(offset_bytes, &samples).is_err() {
            return StreamOutcome::Error;
        }
        if write_message(stdout, &Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us }).is_err() {
            return StreamOutcome::Error;
        }

        // Attend la libération du bloc (tout en répondant à Stats / SelectAudioTrack / Seek).
        loop {
            match read_message(stdin) {
                Ok(Some(Message::AudioBlockRelease { epoch: rel_ep, .. })) if rel_ep == epoch => break,
                Ok(Some(Message::Stats { epoch: st_ep })) if st_ep == epoch => {
                    let reply =
                        Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: session.bitrate_bps() };
                    if write_message(stdout, &reply).is_err() {
                        return StreamOutcome::Error;
                    }
                }
                Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, track_id })) if tr_ep == epoch => {
                    // Refus ou échec : réponse typée, lecture inchangée, le fils continue (jamais fatal).
                    let reply = select_track_reply(session, epoch, track_id);
                    if write_message(stdout, &reply).is_err() {
                        return StreamOutcome::Error;
                    }
                }
                // Réponse attendue d'une époque déjà dépassée (un saut a eu lieu entre-temps) : ignorée.
                Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, .. })) if tr_ep < epoch => {}
                Ok(Some(Message::Seek { epoch: new_epoch, target_us, .. })) => {
                    return StreamOutcome::Seek { new_epoch, target_us };
                }
                _ => return StreamOutcome::Error,
            }
        }
    }
}

/// Exécute une sélection de piste et construit la réponse : format de la nouvelle piste, ou code de refus.
fn select_track_reply(session: &mut AudioDecoderSession, epoch: u32, track_id: u32) -> Message {
    match session.select_track(track_id) {
        Ok(()) => Message::AudioTrackReply {
            epoch,
            track_id,
            code: None,
            sample_rate: session.sample_rate(),
            channels: session.channels(),
        },
        Err(code) => Message::AudioTrackReply { epoch, track_id, code: Some(code), sample_rate: 0, channels: 0 },
    }
}

#[cfg(all(windows, feature = "test-hooks"))]
fn run_synth_hook() -> ExitCode {
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    let Ok(Some(Message::Hello { role: Role::Main })) = read_message(&mut stdin) else {
        return ExitCode::from(2);
    };
    if write_message(&mut stdout, &Message::Hello { role: Role::Audio }).is_err() {
        return ExitCode::from(2);
    }
    let (mut epoch, file_handle, mut start_us) = match read_message(&mut stdin) {
        Ok(Some(Message::Open { epoch, file_handle, start_us })) => (epoch, file_handle, start_us),
        _ => return ExitCode::from(2),
    };
    let Ok(_file) = child_side::take_handed_file(file_handle) else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::OpenFailed });
        return ExitCode::from(3);
    };
    let Some((ring_handle, ring_bytes)) = take_inherited_ring_args() else {
        let _ = write_message(&mut stdout, &Message::Error { code: ErrorCode::Internal });
        return ExitCode::from(3);
    };
    let Ok(mut ring) = PcmRingWriter::from_inherited(ring_handle, ring_bytes) else {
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
    loop {
        match stream_synth_epoch(&mut stdin, &mut stdout, &mut ring, epoch, start_us) {
            StreamOutcome::Eos => {
                if write_message(&mut stdout, &Message::Eos { epoch }).is_err() {
                    return ExitCode::from(2);
                }
                match wait_after_eos(&mut stdin, &mut stdout, epoch, 1_536_000, None) {
                    AfterEos::Switched => {}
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
            StreamOutcome::DecodeError(_) | StreamOutcome::Error => return ExitCode::from(2),
        }
    }
}

#[cfg(all(windows, feature = "test-hooks"))]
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

fn wait_after_eos(
    stdin: &mut impl io::Read,
    stdout: &mut impl Write,
    epoch: u32,
    bitrate_bps: u32,
    mut session: Option<&mut AudioDecoderSession>,
) -> AfterEos {
    loop {
        match read_message(stdin) {
            Ok(None) => return AfterEos::Done,
            Ok(Some(Message::Seek { epoch: new_epoch, target_us, .. })) => {
                return AfterEos::Seek { new_epoch, target_us };
            }
            Ok(Some(Message::Stats { epoch: st_ep })) if st_ep == epoch => {
                let reply = Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: bitrate_bps };
                if write_message(stdout, &reply).is_err() {
                    return AfterEos::Error;
                }
            }
            // La piste finie n'empêche pas d'en changer : le fichier est relu pour la nouvelle. Sans session (banc de test à
            // une piste), la bascule est refusée.
            Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, track_id })) if tr_ep == epoch => {
                let reply = match session.as_deref_mut() {
                    Some(session) => select_track_reply(session, epoch, track_id),
                    None => Message::AudioTrackReply {
                        epoch,
                        track_id,
                        code: Some(ErrorCode::NotSupported),
                        sample_rate: 0,
                        channels: 0,
                    },
                };
                let is_switched = matches!(reply, Message::AudioTrackReply { code: None, .. });
                if write_message(stdout, &reply).is_err() {
                    return AfterEos::Error;
                }
                if is_switched {
                    return AfterEos::Switched;
                }
            }
            Ok(Some(Message::SelectAudioTrack { epoch: tr_ep, .. })) if tr_ep < epoch => {}
            _ => return AfterEos::Error,
        }
    }
}

#[cfg(all(windows, feature = "test-hooks"))]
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

#[cfg(all(windows, feature = "test-hooks"))]
fn maybe_run_test_hook() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--test-synth") {
        return Some(run_synth_hook());
    }
    if args.iter().any(|a| a == "--test-stuck-decoder") {
        // Un appel au décodeur qui ne rend jamais la main, dans le vrai bac à sable.
        crate::watchdog::arm();
        let _call = crate::watchdog::enter();
        loop {
            std::hint::spin_loop();
        }
    }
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

#[cfg(all(windows, feature = "test-hooks"))]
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
            let (ring_handle, ring_bytes) = parse_ring_args().unwrap_or((0x1234, 64 * 1024));
            let (cap, rate, ch) = match mode {
                "bad-rate" => (ring_bytes, 1_000_000u32, 2u8),
                "bad-channels" => (ring_bytes, SAMPLE_RATE, 9u8),
                _ => (5 * 1024 * 1024, SAMPLE_RATE, 2u8),
            };
            // Forge une trame AudioRingInit brute qui contourne la validation côté émetteur.
            let mut body = Vec::new();
            body.push(14); // Kind::AudioRingInit
            body.extend_from_slice(&epoch.to_le_bytes());
            body.extend_from_slice(&ring_handle.to_le_bytes());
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
        "rogue-section" => {
            use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
            use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows::Win32::System::Memory::{
                CreateFileMappingW, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, SEC_RESERVE,
            };
            use windows::core::PCWSTR;

            // Le fils tente d'imposer sa propre section réservée mais non engagée (SEC_RESERVE).
            let cap = parse_ring_args().map_or(64 * 1024, |(_, b)| b);
            // SAFETY : section anonyme locale réservée (non engagée) créée par le fils hostile.
            let Ok(h) = (unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_PROTECTION_FLAGS(PAGE_READWRITE.0 | SEC_RESERVE.0),
                    0,
                    cap,
                    PCWSTR::null(),
                )
            }) else {
                return ExitCode::from(3);
            };
            // SAFETY : poignée créée ci-dessus, gardée vivante le temps de l'envoi.
            let owned = unsafe { OwnedHandle::from_raw_handle(h.0) };
            let init = Message::AudioRingInit(AudioRingInit {
                epoch,
                handle: owned.as_raw_handle() as u64,
                capacity_bytes: cap,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                decoder: "rogue-reserve".to_string(),
            });
            let _ = write_message(&mut stdout, &init);
            let _ = read_message(&mut stdin);
            ExitCode::SUCCESS
        }
        "flood-blocks" => {
            let Some((ring_handle, ring_bytes)) = take_inherited_ring_args() else {
                return ExitCode::from(3);
            };
            let Ok(ring) = PcmRingWriter::from_inherited(ring_handle, ring_bytes) else {
                return ExitCode::from(3);
            };
            let init = Message::AudioRingInit(AudioRingInit {
                epoch,
                handle: ring.raw_handle(),
                capacity_bytes: ring.capacity_bytes(),
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                decoder: "flood-pcm".to_string(),
            });
            if write_message(&mut stdout, &init).is_err() {
                return ExitCode::from(2);
            }
            // Envoie une rafale de 256 blocs sans attendre aucun AudioBlockRelease.
            for idx in 0..256u32 {
                let offset_bytes = (idx * BLOCK_BYTES) % ring.capacity_bytes();
                let msg = Message::AudioBlockReady {
                    epoch,
                    offset_bytes,
                    frames: BLOCK_FRAMES,
                    pts_us: i64::from(idx) * BLOCK_DURATION_US,
                };
                if write_message(&mut stdout, &msg).is_err() {
                    break;
                }
            }
            let _ = read_message(&mut stdin);
            ExitCode::SUCCESS
        }
        "nan" | "inf" => {
            let Some((ring_handle, ring_bytes)) = take_inherited_ring_args() else {
                return ExitCode::from(3);
            };
            let Ok(mut ring) = PcmRingWriter::from_inherited(ring_handle, ring_bytes) else {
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

#[cfg(all(windows, feature = "test-hooks"))]
fn run_confinement_probe(secret_path: &str, tcp_port: u16, udp_port: u16, parent_pid: u32) -> ExitCode {
    use std::net::{TcpStream, UdpSocket};
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
    use windows::Win32::Networking::WinSock::WSAEACCES;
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

    // 3. Connexion TCP externe (`192.0.2.1:80`, RFC 5737 TEST-NET-1) explicitement refusée par Windows
    //    (`WSAEACCES` / `ERROR_ACCESS_DENIED`, jamais un timeout).
    let net_denied =
        |e: &io::Error| matches!(e.raw_os_error(), Some(c) if c == WSAEACCES.0 || c == ERROR_ACCESS_DENIED.0 as i32);
    let ext_tcp = std::net::SocketAddr::from(([192, 0, 2, 1], 80));
    match TcpStream::connect_timeout(&ext_tcp, std::time::Duration::from_millis(800)) {
        Ok(_) => return ExitCode::from(24),
        Err(e) if !net_denied(&e) => return ExitCode::from(25),
        Err(_) => {}
    }
    // Boucle locale TCP : ne doit jamais réussir (pas d'exemption loopback ; vérifié côté parent).
    let local_tcp = std::net::SocketAddr::from(([127, 0, 0, 1], tcp_port));
    if TcpStream::connect_timeout(&local_tcp, std::time::Duration::from_millis(200)).is_ok() {
        return ExitCode::from(24);
    }

    // 4. UDP local : si `bind` ou `send_to` échoue, seul `WSAEACCES` / `ERROR_ACCESS_DENIED` est accepté
    //    (jamais une erreur arbitraire de bind). Si Winsock retourne `Ok` (filtrage WFP asynchrone sur
    //    datagramme), le parent attend 200 ms sur son témoin vérifié et prouve 0 datagramme reçu.
    match UdpSocket::bind("127.0.0.1:0") {
        Err(e) if net_denied(&e) => {}
        Err(_) => return ExitCode::from(26),
        Ok(sock) => {
            if let Err(e) = sock.send_to(b"probe", ("127.0.0.1", udp_port))
                && !net_denied(&e)
            {
                return ExitCode::from(27);
            }
        }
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

#[cfg(all(test, windows))]
mod tests {
    use super::parse_ring_args_from;

    #[test]
    fn parse_ring_args_accepte_une_paire_unique() {
        assert_eq!(parse_ring_args_from(["--ring-handle", "128", "--ring-bytes", "65536"]), Some((128, 65536)));
    }

    #[test]
    fn parse_ring_args_refuse_les_doublons_et_formes_collees() {
        assert_eq!(
            parse_ring_args_from(["--ring-handle", "42", "--ring-handle", "128", "--ring-bytes", "65536"]),
            None
        );
        assert_eq!(
            parse_ring_args_from(["--ring-handle", "128", "--ring-bytes", "4096", "--ring-bytes", "65536"]),
            None
        );
        assert_eq!(parse_ring_args_from(["--ring-handle=42", "--ring-bytes", "65536"]), None);
        assert_eq!(parse_ring_args_from(["--ring-handle", "128", "--ring-bytes=65536"]), None);
        assert_eq!(parse_ring_args_from(["--ring-handle", "128"]), None);
    }

    #[test]
    fn take_handed_file_refuse_les_poignees_stdio_et_invalides() {
        use std::io;
        use std::os::windows::io::AsRawHandle;
        use utsushi_process::child_side;
        for raw in [
            0u64,
            u64::MAX,
            io::stdin().as_raw_handle() as usize as u64,
            io::stdout().as_raw_handle() as usize as u64,
            io::stderr().as_raw_handle() as usize as u64,
        ] {
            assert!(child_side::take_handed_file(raw).is_err(), "poignee {raw:#x} doit etre refusee");
        }
    }
}
