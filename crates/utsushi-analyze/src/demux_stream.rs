//! Mode démultiplexage continu de `utsushi-analyze` (sous-lot F.2d.1).
//!
//! Alimente le canal de paquets v1 (`utsushi_ipc::packet` : `Hello`, `StreamInit`, `VideoPacket`,
//! `Eos`, `Cancel`, `Error`) pour MOV et MKV avec contre-pression `Credit` bornée
//! (`<= MAX_PACKET_QUEUE_ITEMS` = 64 trames, `<= MAX_PACKET_QUEUE_BYTES` = 32 Mio) et commandes
//! `Seek` / arrêt du principal sur le canal de contrôle v3.
//!
//! Zéro `unsafe`, zéro panique, aucun interblocage : les lectures de contrôle et de crédits tournent
//! dans des threads dédiés et réveillent immédiatement la boucle de démultiplexage sur `Seek` ou fermeture.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use utsushi_ipc::packet::{
    MAX_PACKET_CONTROL_FRAME_LEN, MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketKind, PacketMessage,
    StreamInit, VideoPacket, decode_packet_frame, read_packet_message, write_packet_message,
};
use utsushi_ipc::{Container, ErrorCode, IpcError, Kind, Message, Role, decode_frame, read_message, write_message};

use crate::demux::mkv::MkvDemuxer;
use crate::{MovDemuxer, ProbeError, ServeError, probe, reply};

/// Fenêtre de contre-pression du mode démultiplexage continu, toujours bornée par le contrat v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemuxStreamConfig {
    pub max_queued_packets: usize,
    pub max_queued_bytes: usize,
}

impl Default for DemuxStreamConfig {
    fn default() -> Self {
        Self { max_queued_packets: MAX_PACKET_QUEUE_ITEMS, max_queued_bytes: MAX_PACKET_QUEUE_BYTES }
    }
}

impl DemuxStreamConfig {
    fn clamped(self) -> Self {
        Self {
            max_queued_packets: self.max_queued_packets.clamp(1, MAX_PACKET_QUEUE_ITEMS),
            max_queued_bytes: self.max_queued_bytes.clamp(1, MAX_PACKET_QUEUE_BYTES),
        }
    }
}

enum ActiveDemuxer<R> {
    Mov(MovDemuxer<R>),
    Mkv(MkvDemuxer<R>),
}

impl<R: Read + Seek> ActiveDemuxer<R> {
    fn open(container: Container, mut reader: R) -> Result<Self, ErrorCode> {
        reader.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
        match container {
            Container::Mov => MovDemuxer::open(reader).map(Self::Mov).map_err(|e| e.code()),
            Container::Mkv => MkvDemuxer::open(reader).map(Self::Mkv).map_err(|e| e.code()),
            _ => Err(ErrorCode::UnsupportedFormat),
        }
    }

    fn stream_init(&self, epoch: u32) -> Result<StreamInit, ErrorCode> {
        let init = match self {
            Self::Mov(demux) => demux.track().to_stream_init(epoch),
            Self::Mkv(demux) => {
                let cfg = demux.video_config();
                StreamInit {
                    epoch,
                    codec: cfg.codec,
                    width: cfg.width,
                    height: cfg.height,
                    matrix: cfg.matrix,
                    full_range: cfg.full_range,
                    sar: cfg.sar,
                    rotation: cfg.rotation,
                    codec_private: cfg.codec_private.clone(),
                }
            }
        };
        PacketMessage::StreamInit(init.clone()).validate().map_err(|_| ErrorCode::CorruptMedia)?;
        Ok(init)
    }

    fn next_packet(&mut self, epoch: u32) -> Result<Option<VideoPacket>, ErrorCode> {
        match self {
            Self::Mov(demux) => match demux.next_packet() {
                Ok(Some(pkt)) => Ok(Some(pkt.to_video_packet(epoch))),
                Ok(None) => Ok(None),
                Err(err) => Err(err.code()),
            },
            Self::Mkv(demux) => match demux.next_packet() {
                Ok(Some(pkt)) => Ok(Some(VideoPacket {
                    epoch,
                    pts_us: pkt.pts_us,
                    dts_us: pkt.dts_us,
                    is_keyframe: pkt.is_keyframe,
                    discontinuity: pkt.discontinuity,
                    data: pkt.data,
                })),
                Ok(None) => Ok(None),
                Err(err) => Err(err.code()),
            },
        }
    }

    fn seek(&mut self, target_us: i64) -> Result<(), ErrorCode> {
        match self {
            Self::Mov(demux) => demux.seek(target_us).map_err(|e| e.code()),
            Self::Mkv(demux) => demux.seek(target_us).map_err(|e| e.code()),
        }
    }
}

/// Délai borné pour laisser le thread d'écriture purger `Cancel` ou `Error` quand le lecteur est actif,
/// sans jamais bloquer si le tube OS est plein et le lecteur muet.
const TERMINAL_DRAIN_WAIT: Duration = Duration::from_millis(100);

struct SharedState {
    current_epoch: u32,
    credit_packets: usize,
    credit_bytes: usize,
    pending_epoch_credit: Option<(u32, usize, usize)>,
    max_packets: usize,
    max_bytes: usize,
    pending_seek: Option<(u32, i64)>,
    control_closed: bool,
    control_error: Option<ServeError>,
    packet_closed: bool,
    outbox: VecDeque<PacketMessage>,
    writer_stop: bool,
    writer_done: bool,
}

impl SharedState {
    fn new(cfg: DemuxStreamConfig, open_epoch: u32) -> Self {
        let cfg = cfg.clamped();
        Self {
            current_epoch: open_epoch,
            credit_packets: cfg.max_queued_packets,
            credit_bytes: cfg.max_queued_bytes,
            pending_epoch_credit: None,
            max_packets: cfg.max_queued_packets,
            max_bytes: cfg.max_queued_bytes,
            pending_seek: None,
            control_closed: false,
            control_error: None,
            packet_closed: false,
            outbox: VecDeque::new(),
            writer_stop: false,
            writer_done: false,
        }
    }

    fn add_credit(&mut self, epoch: u32, packets: u32, bytes: u32) {
        if epoch < self.current_epoch {
            return;
        }
        if epoch == self.current_epoch {
            self.credit_packets = self.credit_packets.saturating_add(packets as usize).min(self.max_packets);
            self.credit_bytes = self.credit_bytes.saturating_add(bytes as usize).min(self.max_bytes);
            return;
        }
        // Un crédit pour une époque future peut arriver sur le tube paquets juste avant que le `Seek`
        // correspondant ne soit consommé sur le tube de contrôle : on le conserve pour cette époque seule.
        match self.pending_epoch_credit {
            Some((pending_ep, p, b)) if pending_ep == epoch => {
                self.pending_epoch_credit = Some((
                    epoch,
                    p.saturating_add(packets as usize).min(self.max_packets),
                    b.saturating_add(bytes as usize).min(self.max_bytes),
                ));
            }
            Some((pending_ep, _, _)) if pending_ep > epoch => {}
            _ => {
                self.pending_epoch_credit =
                    Some((epoch, (packets as usize).min(self.max_packets), (bytes as usize).min(self.max_bytes)));
            }
        }
    }

    fn reset_epoch(&mut self, new_epoch: u32) {
        self.current_epoch = new_epoch;
        self.credit_packets = 0;
        self.credit_bytes = 0;
        self.outbox.clear();
        if let Some((pending_ep, p, b)) = self.pending_epoch_credit {
            if pending_ep == new_epoch {
                self.credit_packets = p.min(self.max_packets);
                self.credit_bytes = b.min(self.max_bytes);
                self.pending_epoch_credit = None;
            } else if pending_ep < new_epoch {
                self.pending_epoch_credit = None;
            }
        }
    }

    fn has_credit(&self, packets: usize, bytes: usize) -> bool {
        self.credit_packets >= packets && self.credit_bytes >= bytes
    }

    fn consume_credit(&mut self, packets: usize, bytes: usize) {
        self.credit_packets = self.credit_packets.saturating_sub(packets);
        self.credit_bytes = self.credit_bytes.saturating_sub(bytes);
    }
}

enum WaitOutcome {
    Granted,
    Seek(u32, i64),
    Stop,
    Error(ServeError),
}

/// Sert une session de démultiplexage continu avec canaux séparés :
/// - `control_in` / `control_out` : contrôle `utsushi-ipc` v3 (`Hello`, `Open`, `Probe`, `Seek`, `Error`) ;
/// - `packet_in` / `packet_out` : canal de paquets v1 (`Hello`, `StreamInit`, `VideoPacket`, `Eos`, `Cancel`, `Credit`, `Error`).
pub fn serve_demux_stream<R, CI, CO, PI, PO, F>(
    mut control_in: CI,
    mut control_out: CO,
    mut packet_in: PI,
    packet_out: PO,
    config: DemuxStreamConfig,
    open: F,
) -> Result<(), ServeError>
where
    R: Read + Seek,
    CI: Read + Send + 'static,
    CO: Write,
    PI: Read + Send + 'static,
    PO: Write + Send + 'static,
    F: FnOnce(u64) -> io::Result<R>,
{
    let Some((demux, open_epoch, start_us)) = handshake_and_open(&mut control_in, &mut control_out, open)? else {
        return Ok(());
    };

    let shared = Arc::new((Mutex::new(SharedState::new(config, open_epoch)), Condvar::new()));
    let _writer = spawn_writer(packet_out, Arc::clone(&shared));

    let ctrl_shared = Arc::clone(&shared);
    let _ctrl_reader = thread::spawn(move || {
        loop {
            match read_message(&mut control_in) {
                Ok(Some(Message::Seek { epoch, target_us, .. })) => {
                    let mut st = ctrl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.pending_seek = Some((epoch, target_us));
                    ctrl_shared.1.notify_all();
                }
                Ok(Some(other)) => {
                    let mut st = ctrl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.control_error = Some(ServeError::Unexpected(other.kind()));
                    ctrl_shared.1.notify_all();
                    return;
                }
                Ok(None) => {
                    let mut st = ctrl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.control_closed = true;
                    ctrl_shared.1.notify_all();
                    return;
                }
                Err(err) => {
                    let mut st = ctrl_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.control_error = Some(ServeError::Ipc(err));
                    ctrl_shared.1.notify_all();
                    return;
                }
            }
        }
    });

    let pkt_shared = Arc::clone(&shared);
    let _pkt_reader = thread::spawn(move || {
        loop {
            match read_packet_message(&mut packet_in) {
                Ok(Some(PacketMessage::Credit { epoch, packets, bytes })) => {
                    let mut st = pkt_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.add_credit(epoch, packets, bytes);
                    pkt_shared.1.notify_all();
                }
                Ok(Some(_)) | Ok(None) | Err(_) => {
                    let mut st = pkt_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.packet_closed = true;
                    pkt_shared.1.notify_all();
                    return;
                }
            }
        }
    });

    run_demux_loop(demux, open_epoch, start_us, &shared)
}

/// Variante sur deux flux `stdin` / `stdout` (mode `--demux-stream` de `utsushi-analyze-child`) :
/// poignée de main `Hello` + `Open` + `Probe` (v3), puis `stdout` passe en flux `PacketMessage` v1 pur
/// tandis que `stdin` multiplexe `Message::Seek` (tag 9) et `PacketMessage::Credit` (tag 6).
pub fn serve_demux_stdio<R, I, O, F>(
    mut input: I,
    mut output: O,
    config: DemuxStreamConfig,
    open: F,
) -> Result<(), ServeError>
where
    R: Read + Seek,
    I: Read + Send + 'static,
    O: Write + Send + 'static,
    F: FnOnce(u64) -> io::Result<R>,
{
    let Some((demux, open_epoch, start_us)) = handshake_and_open(&mut input, &mut output, open)? else {
        return Ok(());
    };

    let shared = Arc::new((Mutex::new(SharedState::new(config, open_epoch)), Condvar::new()));
    let _writer = spawn_writer(output, Arc::clone(&shared));

    let in_shared = Arc::clone(&shared);
    let _reader = thread::spawn(move || {
        loop {
            match read_stdio_command(&mut input) {
                Ok(Some(StdioCommand::Seek { epoch, target_us })) => {
                    let mut st = in_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.pending_seek = Some((epoch, target_us));
                    in_shared.1.notify_all();
                }
                Ok(Some(StdioCommand::Credit { epoch, packets, bytes })) => {
                    let mut st = in_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.add_credit(epoch, packets, bytes);
                    in_shared.1.notify_all();
                }
                Ok(None) => {
                    let mut st = in_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.control_closed = true;
                    in_shared.1.notify_all();
                    return;
                }
                Err(err) => {
                    let mut st = in_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.control_error = Some(err);
                    in_shared.1.notify_all();
                    return;
                }
            }
        }
    });

    run_demux_loop(demux, open_epoch, start_us, &shared)
}

enum StdioCommand {
    Seek { epoch: u32, target_us: i64 },
    Credit { epoch: u32, packets: u32, bytes: u32 },
}

fn read_stdio_command(input: &mut impl Read) -> Result<Option<StdioCommand>, ServeError> {
    let mut len_buf = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        let Some(slice) = len_buf.get_mut(got..) else {
            return Err(ServeError::Ipc(IpcError::Truncated));
        };
        match input.read(slice) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(ServeError::Ipc(IpcError::Truncated)),
            Ok(n) => got = got.saturating_add(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ServeError::Ipc(IpcError::Io(e.kind()))),
        }
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(ServeError::Ipc(IpcError::EmptyFrame));
    }
    if len > MAX_PACKET_CONTROL_FRAME_LEN {
        return Err(ServeError::Ipc(IpcError::FrameTooLarge(len)));
    }
    let mut frame = [0u8; MAX_PACKET_CONTROL_FRAME_LEN];
    let Some(buf) = frame.get_mut(..len) else {
        return Err(ServeError::Ipc(IpcError::FrameTooLarge(len)));
    };
    input.read_exact(buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ServeError::Ipc(IpcError::Truncated),
        kind => ServeError::Ipc(IpcError::Io(kind)),
    })?;
    let tag = buf.first().copied().unwrap_or(0);
    if tag == PacketKind::Credit.to_wire() {
        match decode_packet_frame(buf) {
            Ok(PacketMessage::Credit { epoch, packets, bytes }) => {
                Ok(Some(StdioCommand::Credit { epoch, packets, bytes }))
            }
            _ => Err(ServeError::Ipc(IpcError::UnknownTag(tag))),
        }
    } else if tag == Kind::Seek as u8 {
        match decode_frame(buf).map_err(ServeError::Ipc)? {
            Message::Seek { epoch, target_us, .. } => Ok(Some(StdioCommand::Seek { epoch, target_us })),
            other => Err(ServeError::Unexpected(other.kind())),
        }
    } else {
        Err(ServeError::Ipc(IpcError::UnknownTag(tag)))
    }
}

fn handshake_and_open<R: Read + Seek>(
    control_in: &mut impl Read,
    control_out: &mut impl Write,
    open: impl FnOnce(u64) -> io::Result<R>,
) -> Result<Option<(ActiveDemuxer<R>, u32, i64)>, ServeError> {
    match receive_ctrl(control_in) {
        Ok(Message::Hello { role: Role::Main }) => {}
        Ok(other) => return Err(ServeError::Unexpected(other.kind())),
        Err(error @ ServeError::Ipc(IpcError::UnsupportedVersion(_))) => {
            let _ = send_ctrl(control_out, &Message::Hello { role: Role::Analyze });
            return Err(error);
        }
        Err(error) => return Err(error),
    }
    send_ctrl(control_out, &Message::Hello { role: Role::Analyze })?;

    let (epoch, file_handle, start_us) = match receive_ctrl(control_in)? {
        Message::Open { epoch, file_handle, start_us } => (epoch, file_handle, start_us),
        other => return Err(ServeError::Unexpected(other.kind())),
    };
    let mut reader = match open(file_handle) {
        Ok(reader) => reader,
        Err(error) => {
            send_ctrl(control_out, &reply(Err(ProbeError::Io(error.kind()))))?;
            return Ok(None);
        }
    };
    let info = match probe(&mut reader) {
        Ok(info) => info,
        Err(error) => {
            send_ctrl(control_out, &reply(Err(error)))?;
            return Ok(None);
        }
    };
    let demux = match ActiveDemuxer::open(info.container, reader) {
        Ok(demux) => demux,
        Err(code) => {
            send_ctrl(control_out, &Message::Error { code })?;
            return Ok(None);
        }
    };
    send_ctrl(control_out, &Message::Probe(info))?;
    Ok(Some((demux, epoch, start_us)))
}

fn spawn_writer<W: Write + Send + 'static>(
    mut packet_out: W,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        loop {
            let next = {
                let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(msg) = st.outbox.pop_front() {
                        break Some(msg);
                    }
                    if st.writer_stop || st.packet_closed {
                        st.writer_done = true;
                        shared.1.notify_all();
                        break None;
                    }
                    st = shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            let Some(msg) = next else {
                return;
            };
            if write_packet_message(&mut packet_out, &msg).is_err() || packet_out.flush().is_err() {
                let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                st.packet_closed = true;
                st.outbox.clear();
                st.writer_done = true;
                shared.1.notify_all();
                return;
            }
        }
    })
}

fn finish_with_terminal(shared: &Arc<(Mutex<SharedState>, Condvar)>, msg: PacketMessage) {
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    st.outbox.clear();
    if !st.packet_closed {
        st.outbox.push_back(msg);
    }
    st.writer_stop = true;
    shared.1.notify_all();
    let _ = shared.1.wait_timeout_while(st, TERMINAL_DRAIN_WAIT, |s| !s.writer_done);
}

fn apply_seek<R: Read + Seek>(
    demux: &mut ActiveDemuxer<R>,
    current_epoch: u32,
    new_epoch: u32,
    target_us: i64,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
) -> Result<u32, Option<ServeError>> {
    if new_epoch <= current_epoch {
        finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
        return Err(Some(ServeError::Unexpected(Kind::Seek)));
    }
    if let Err(code) = demux.seek(target_us) {
        finish_with_terminal(shared, PacketMessage::Error { code });
        return Err(None);
    }
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    st.reset_epoch(new_epoch);
    shared.1.notify_all();
    Ok(new_epoch)
}

fn run_demux_loop<R: Read + Seek>(
    mut demux: ActiveDemuxer<R>,
    open_epoch: u32,
    start_us: i64,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
) -> Result<(), ServeError> {
    // Envoie la poignée de main du canal de paquets v1 (consomme 1 crédit item, 0 octet).
    match wait_credit_and_enqueue(shared, 1, PacketMessage::Hello { role: Role::Analyze }) {
        WaitOutcome::Granted => {}
        WaitOutcome::Stop | WaitOutcome::Seek(_, _) => {
            finish_with_terminal(shared, PacketMessage::Cancel { epoch: open_epoch });
            return Ok(());
        }
        WaitOutcome::Error(err) => {
            finish_with_terminal(shared, PacketMessage::Cancel { epoch: open_epoch });
            return Err(err);
        }
    }

    let mut current_epoch = open_epoch;
    if start_us > 0
        && let Err(code) = demux.seek(start_us)
    {
        finish_with_terminal(shared, PacketMessage::Error { code });
        return Ok(());
    }

    let mut need_stream_init = true;
    let mut at_eos = false;

    loop {
        if let Some(outcome) = poll_control(shared) {
            match outcome {
                WaitOutcome::Seek(new_epoch, target_us) => {
                    match apply_seek(&mut demux, current_epoch, new_epoch, target_us, shared) {
                        Ok(ep) => {
                            current_epoch = ep;
                            need_stream_init = true;
                            at_eos = false;
                            continue;
                        }
                        Err(Some(err)) => return Err(err),
                        Err(None) => return Ok(()),
                    }
                }
                WaitOutcome::Stop => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Ok(());
                }
                WaitOutcome::Error(err) => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Err(err);
                }
                WaitOutcome::Granted => {}
            }
        }

        if need_stream_init {
            let init = match demux.stream_init(current_epoch) {
                Ok(init) => init,
                Err(code) => {
                    finish_with_terminal(shared, PacketMessage::Error { code });
                    return Ok(());
                }
            };
            let msg = PacketMessage::StreamInit(init);
            match wait_credit_and_enqueue(shared, 1, msg) {
                WaitOutcome::Granted => {
                    need_stream_init = false;
                }
                WaitOutcome::Seek(new_epoch, target_us) => {
                    match apply_seek(&mut demux, current_epoch, new_epoch, target_us, shared) {
                        Ok(ep) => {
                            current_epoch = ep;
                            need_stream_init = true;
                            at_eos = false;
                        }
                        Err(Some(err)) => return Err(err),
                        Err(None) => return Ok(()),
                    }
                }
                WaitOutcome::Stop => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Ok(());
                }
                WaitOutcome::Error(err) => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Err(err);
                }
            }
            continue;
        }

        if at_eos {
            match wait_for_control(shared) {
                WaitOutcome::Seek(new_epoch, target_us) => {
                    match apply_seek(&mut demux, current_epoch, new_epoch, target_us, shared) {
                        Ok(ep) => {
                            current_epoch = ep;
                            need_stream_init = true;
                            at_eos = false;
                        }
                        Err(Some(err)) => return Err(err),
                        Err(None) => return Ok(()),
                    }
                }
                WaitOutcome::Stop => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Ok(());
                }
                WaitOutcome::Error(err) => {
                    finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                    return Err(err);
                }
                WaitOutcome::Granted => {}
            }
            continue;
        }

        match demux.next_packet(current_epoch) {
            Ok(Some(pkt)) => {
                let msg = PacketMessage::VideoPacket(pkt);
                match wait_credit_and_enqueue(shared, 1, msg) {
                    WaitOutcome::Granted => {}
                    WaitOutcome::Seek(new_epoch, target_us) => {
                        match apply_seek(&mut demux, current_epoch, new_epoch, target_us, shared) {
                            Ok(ep) => {
                                current_epoch = ep;
                                need_stream_init = true;
                                at_eos = false;
                            }
                            Err(Some(err)) => return Err(err),
                            Err(None) => return Ok(()),
                        }
                    }
                    WaitOutcome::Stop => {
                        finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                        return Ok(());
                    }
                    WaitOutcome::Error(err) => {
                        finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                        return Err(err);
                    }
                }
            }
            Ok(None) => {
                let msg = PacketMessage::Eos { epoch: current_epoch };
                match wait_credit_and_enqueue(shared, 1, msg) {
                    WaitOutcome::Granted => {
                        at_eos = true;
                    }
                    WaitOutcome::Seek(new_epoch, target_us) => {
                        match apply_seek(&mut demux, current_epoch, new_epoch, target_us, shared) {
                            Ok(ep) => {
                                current_epoch = ep;
                                need_stream_init = true;
                                at_eos = false;
                            }
                            Err(Some(err)) => return Err(err),
                            Err(None) => return Ok(()),
                        }
                    }
                    WaitOutcome::Stop => {
                        finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                        return Ok(());
                    }
                    WaitOutcome::Error(err) => {
                        finish_with_terminal(shared, PacketMessage::Cancel { epoch: current_epoch });
                        return Err(err);
                    }
                }
            }
            Err(code) => {
                finish_with_terminal(shared, PacketMessage::Error { code });
                return Ok(());
            }
        }
    }
}

fn poll_control(shared: &Arc<(Mutex<SharedState>, Condvar)>) -> Option<WaitOutcome> {
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(err) = st.control_error.take() {
        return Some(WaitOutcome::Error(err));
    }
    if st.control_closed || st.packet_closed {
        return Some(WaitOutcome::Stop);
    }
    if let Some((epoch, target_us)) = st.pending_seek.take() {
        return Some(WaitOutcome::Seek(epoch, target_us));
    }
    None
}

fn wait_for_control(shared: &Arc<(Mutex<SharedState>, Condvar)>) -> WaitOutcome {
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(err) = st.control_error.take() {
            return WaitOutcome::Error(err);
        }
        if st.control_closed || st.packet_closed {
            return WaitOutcome::Stop;
        }
        if let Some((epoch, target_us)) = st.pending_seek.take() {
            return WaitOutcome::Seek(epoch, target_us);
        }
        st = shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

fn wait_credit_and_enqueue(
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    packets: usize,
    msg: PacketMessage,
) -> WaitOutcome {
    let bytes = msg.queued_bytes();
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(err) = st.control_error.take() {
            return WaitOutcome::Error(err);
        }
        if st.control_closed || st.packet_closed {
            return WaitOutcome::Stop;
        }
        if let Some((epoch, target_us)) = st.pending_seek.take() {
            return WaitOutcome::Seek(epoch, target_us);
        }
        if st.has_credit(packets, bytes) {
            st.consume_credit(packets, bytes);
            st.outbox.push_back(msg);
            shared.1.notify_all();
            return WaitOutcome::Granted;
        }
        st = shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

fn receive_ctrl(input: &mut impl Read) -> Result<Message, ServeError> {
    read_message(input).map_err(ServeError::Ipc)?.ok_or(ServeError::Disconnected)
}

fn send_ctrl(output: &mut impl Write, message: &Message) -> Result<(), ServeError> {
    write_message(output, message).map(drop).map_err(ServeError::Ipc)?;
    output.flush().map_err(|e| ServeError::Ipc(IpcError::Io(e.kind())))
}
