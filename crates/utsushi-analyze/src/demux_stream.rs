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

use crate::demux::avi::AviDemuxer;
use crate::demux::mkv::MkvDemuxer;
use crate::demux::{self, VideoTrackConfig};
use crate::{MovDemuxer, ProbeError, ServeError, probe, reply};

/// Fenêtre de contre-pression du mode démultiplexage continu, toujours bornée par le contrat v1.
///
/// `max_queued_packets` borne les trames de données (`StreamInit`, `VideoPacket`, `Eos`) et la file
/// en régime normal ; sur le chemin terminal (`Cancel` ou `Error`), une réserve fixe de contrôle
/// (`CONTROL_RESERVE_ITEMS` = 2 : au plus `Hello` et un message terminal, 0 octet) s'applique
/// après purge des trames de données, si bien que la file ne dépasse jamais
/// `max_queued_packets.max(CONTROL_RESERVE_ITEMS)` ni `MAX_PACKET_QUEUE_ITEMS`.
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
    Avi(AviDemuxer<R>),
}

impl<R: Read + Seek> ActiveDemuxer<R> {
    fn open(container: Container, mut reader: R) -> Result<Self, ErrorCode> {
        reader.seek(SeekFrom::Start(0)).map_err(|_| ErrorCode::OpenFailed)?;
        match container {
            Container::Mov => MovDemuxer::open(reader).map(Self::Mov).map_err(|e| e.code()),
            // Lus par Media Foundation sous Windows : seul le décodeur macOS demande ces deux conteneurs par paquets.
            Container::Mp4 => MovDemuxer::open_mp4(reader).map(Self::Mov).map_err(|e| e.code()),
            Container::Avi => AviDemuxer::open(reader).map(Self::Avi).map_err(|e| e.code()),
            Container::Mkv => MkvDemuxer::open(reader).map(Self::Mkv).map_err(|e| e.code()),
            _ => Err(ErrorCode::UnsupportedFormat),
        }
    }

    fn stream_init(&self, epoch: u32) -> Result<StreamInit, ErrorCode> {
        let init = match self {
            Self::Mov(demux) => demux.track().to_stream_init(epoch),
            Self::Mkv(demux) => init_of(demux.video_config(), epoch),
            Self::Avi(demux) => init_of(demux.video_config(), epoch),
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
            Self::Mkv(demux) => packet_of(demux.next_packet(), epoch),
            Self::Avi(demux) => packet_of(demux.next_packet(), epoch),
        }
    }

    fn seek(&mut self, target_us: i64) -> Result<(), ErrorCode> {
        match self {
            Self::Mov(demux) => demux.seek(target_us).map_err(|e| e.code()),
            Self::Mkv(demux) => demux.seek(target_us).map_err(|e| e.code()),
            Self::Avi(demux) => demux.seek(target_us).map_err(|e| e.code()),
        }
    }
}

fn init_of(config: &VideoTrackConfig, epoch: u32) -> StreamInit {
    StreamInit {
        epoch,
        codec: config.codec,
        width: config.width,
        height: config.height,
        matrix: config.matrix,
        full_range: config.full_range,
        sar: config.sar,
        rotation: config.rotation,
        codec_private: config.codec_private.clone(),
    }
}

fn packet_of(
    packet: Result<Option<demux::DemuxPacket>, demux::DemuxError>,
    epoch: u32,
) -> Result<Option<VideoPacket>, ErrorCode> {
    let packet = packet.map_err(|error| error.code())?;
    Ok(packet.map(|packet| VideoPacket {
        epoch,
        pts_us: packet.pts_us,
        dts_us: packet.dts_us,
        is_keyframe: packet.is_keyframe,
        discontinuity: packet.discontinuity,
        data: packet.data,
    }))
}

/// Délai borné pour laisser le thread d'écriture purger `Cancel` ou `Error` quand le lecteur est actif,
/// sans jamais bloquer si le tube OS est plein et le lecteur muet.
const TERMINAL_DRAIN_WAIT: Duration = Duration::from_millis(100);

/// Réserve fixe de contrôle pour le chemin terminal (`Hello` + 1 message terminal `Cancel` ou `Error`,
/// 0 octet en file).
///
/// En régime normal, `has_outbox_capacity` borne `outbox` à `max_packets` (au plus
/// `MAX_PACKET_QUEUE_ITEMS` = 64). Sur `finish_with_terminal`, toutes les trames non-`Hello`
/// sont purgées avant l'ajout du message terminal : la file contient alors au plus
/// `CONTROL_RESERVE_ITEMS` (2) trames de contrôle et 0 trame de données, donc jamais plus de
/// `max_packets.max(CONTROL_RESERVE_ITEMS)` trames au total (toujours `<= MAX_PACKET_QUEUE_ITEMS`).
const CONTROL_RESERVE_ITEMS: usize = 2;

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
    outbox_bytes: usize,
    hello_enqueued: bool,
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
            outbox_bytes: 0,
            hello_enqueued: false,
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
        // `Hello` v1 ouvre la session paquets et ne doit jamais être purgé par un `Seek`.
        self.purge_non_hello_outbox();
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

    fn max_outbox_items(&self) -> usize {
        self.max_packets.max(CONTROL_RESERVE_ITEMS)
    }

    fn is_control_frame(msg: &PacketMessage) -> bool {
        matches!(msg, PacketMessage::Hello { .. } | PacketMessage::Cancel { .. } | PacketMessage::Error { .. })
    }

    fn outbox_data_len(&self) -> usize {
        self.outbox.iter().filter(|msg| !Self::is_control_frame(msg)).count()
    }

    fn has_outbox_capacity(&self, packets: usize, bytes: usize) -> bool {
        self.outbox.len().saturating_add(packets) <= self.max_packets
            && self.outbox_bytes.saturating_add(bytes) <= self.max_bytes
    }

    fn push_outbox(&mut self, msg: PacketMessage) {
        self.outbox_bytes = self.outbox_bytes.saturating_add(msg.queued_bytes());
        self.outbox.push_back(msg);
        debug_assert!(self.outbox.len() <= self.max_outbox_items());
        debug_assert!(self.outbox_data_len() <= self.max_packets);
        debug_assert!(self.outbox_bytes <= self.max_bytes);
    }

    fn pop_outbox(&mut self) -> Option<PacketMessage> {
        let msg = self.outbox.pop_front()?;
        self.outbox_bytes = self.outbox_bytes.saturating_sub(msg.queued_bytes());
        Some(msg)
    }

    fn clear_outbox(&mut self) {
        self.outbox.clear();
        self.outbox_bytes = 0;
    }

    fn purge_non_hello_outbox(&mut self) {
        self.outbox.retain(|msg| matches!(msg, PacketMessage::Hello { .. }));
        self.outbox_bytes = self.outbox.iter().fold(0usize, |acc, msg| acc.saturating_add(msg.queued_bytes()));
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
        let mut saw_decode_hello = false;
        loop {
            match read_packet_message(&mut packet_in) {
                Ok(Some(PacketMessage::Hello { role: Role::Decode })) if !saw_decode_hello => {
                    saw_decode_hello = true;
                }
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
                    if let Some(msg) = st.pop_outbox() {
                        shared.1.notify_all();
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
                st.clear_outbox();
                st.writer_done = true;
                shared.1.notify_all();
                return;
            }
        }
    })
}

fn finish_with_terminal(shared: &Arc<(Mutex<SharedState>, Condvar)>, msg: PacketMessage) {
    debug_assert!(matches!(msg, PacketMessage::Cancel { .. } | PacketMessage::Error { .. }));
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    // Préserve `Hello` v1 s'il est encore en file : il doit toujours sortir en premier, y compris sur le chemin terminal.
    // Toutes les trames de données sont purgées : la file n'utilise alors que la réserve fixe de contrôle
    // (`CONTROL_RESERVE_ITEMS` = 2 : au plus `Hello` + 1 message terminal, 0 octet).
    st.purge_non_hello_outbox();
    if !st.packet_closed {
        if !st.hello_enqueued {
            st.push_outbox(PacketMessage::Hello { role: Role::Analyze });
            st.hello_enqueued = true;
        }
        st.push_outbox(msg);
        debug_assert!(st.outbox.len() <= CONTROL_RESERVE_ITEMS);
        debug_assert!(st.outbox.len() <= st.max_outbox_items());
        debug_assert_eq!(st.outbox_data_len(), 0);
        debug_assert_eq!(st.outbox_bytes, 0);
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
    // Envoie la poignée de main du canal de paquets v1 (consomme 1 crédit item, 0 octet) sans
    // jamais être annulé par un `Seek` arrivé tôt : un `Seek` éventuel reste en attente et sera
    // traité immédiatement après dans la boucle.
    match enqueue_hello(shared) {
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
    let has_pending_seek = {
        let st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_seek.is_some()
    };
    if start_us > 0
        && !has_pending_seek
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

fn enqueue_hello(shared: &Arc<(Mutex<SharedState>, Condvar)>) -> WaitOutcome {
    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(err) = st.control_error.take() {
            return WaitOutcome::Error(err);
        }
        if st.control_closed || st.packet_closed {
            return WaitOutcome::Stop;
        }
        if st.has_credit(1, 0) && st.has_outbox_capacity(1, 0) {
            st.consume_credit(1, 0);
            st.push_outbox(PacketMessage::Hello { role: Role::Analyze });
            st.hello_enqueued = true;
            shared.1.notify_all();
            return WaitOutcome::Granted;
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
        if st.has_credit(packets, bytes) && st.has_outbox_capacity(packets, bytes) {
            st.consume_credit(packets, bytes);
            st.push_outbox(msg);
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use utsushi_ipc::packet::PacketSession;

    #[test]
    fn reset_epoch_preserves_queued_hello_and_purges_old_epoch() {
        let mut st = SharedState::new(DemuxStreamConfig::default(), 1);
        st.outbox.push_back(PacketMessage::Hello { role: Role::Analyze });
        st.outbox.push_back(PacketMessage::Eos { epoch: 1 });

        st.reset_epoch(2);

        assert_eq!(st.outbox.len(), 1, "Hello v1 ne doit jamais etre purge par un Seek");
        assert_eq!(st.outbox.front(), Some(&PacketMessage::Hello { role: Role::Analyze }));
    }

    #[test]
    fn early_seek_already_pending_before_loop_preserves_hello_and_runs_epoch_2() {
        let mkv = crate::corpus_mkv::reference_mkv_h264();
        let demux = ActiveDemuxer::open(Container::Mkv, Cursor::new(mkv)).expect("open mkv");

        let shared = Arc::new((Mutex::new(SharedState::new(DemuxStreamConfig::default(), 1)), Condvar::new()));
        {
            let mut st = shared.0.lock().expect("lock");
            // Simule un Seek recu juste apres Probe, avant meme que run_demux_loop n'enfile Hello,
            // avec le credit associe pour l'epoque 2.
            st.pending_seek = Some((2, 0));
            st.add_credit(2, 16, 1024 * 1024);
        }

        let shared_loop = Arc::clone(&shared);
        let loop_handle = thread::spawn(move || run_demux_loop(demux, 1, 0, &shared_loop));

        // Attend que la boucle ait enfile Hello, traite le Seek (epoque 2) et produit jusqu'a Eos.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let drained: Vec<PacketMessage> = loop {
            let mut st = shared.0.lock().expect("lock");
            let has_eos = st.outbox.iter().any(|m| matches!(m, PacketMessage::Eos { epoch: 2 }));
            let done_early = st.writer_stop;
            if has_eos || done_early || std::time::Instant::now() >= deadline {
                let items: Vec<PacketMessage> = st.outbox.drain(..).collect();
                st.control_closed = true;
                shared.1.notify_all();
                break items;
            }
            let (guard, _) = shared.1.wait_timeout(st, Duration::from_millis(20)).expect("wait");
            drop(guard);
        };

        let res = loop_handle.join().expect("join loop");
        assert!(res.is_ok(), "{res:?}");

        assert!(!drained.is_empty(), "aucun message produit dans outbox");
        assert_eq!(
            drained.first(),
            Some(&PacketMessage::Hello { role: Role::Analyze }),
            "Hello v1 doit etre le 1er message et jamais purge par un Seek tot : {drained:?}"
        );

        let mut session = PacketSession::new();
        let mut saw_epoch2_init = false;
        let mut saw_epoch2_pkt = false;
        for msg in &drained {
            assert!(
                !matches!(msg, PacketMessage::Cancel { .. }),
                "Seek tot ne doit pas annuler la session : {drained:?}"
            );
            session.receive(msg).unwrap_or_else(|e| panic!("invalide pour le decodeur ({e:?}): {msg:?}"));
            match msg {
                PacketMessage::StreamInit(s) if s.epoch == 2 => saw_epoch2_init = true,
                PacketMessage::VideoPacket(p) if p.epoch == 2 => saw_epoch2_pkt = true,
                _ => {}
            }
        }
        assert!(saw_epoch2_init && saw_epoch2_pkt, "epoque 2 attendue apres Hello : {drained:?}");
    }

    #[test]
    fn outbox_enforces_packet_and_byte_limits_despite_excess_credits() {
        // Limite trames (64)
        let mut st = SharedState::new(DemuxStreamConfig::default(), 1);
        for _ in 0..MAX_PACKET_QUEUE_ITEMS {
            assert!(st.has_credit(1, 0) && st.has_outbox_capacity(1, 0));
            st.consume_credit(1, 0);
            st.push_outbox(PacketMessage::Eos { epoch: 1 });
        }
        st.add_credit(1, MAX_PACKET_QUEUE_ITEMS as u32, MAX_PACKET_QUEUE_BYTES as u32);
        assert!(st.has_credit(1, 0));
        assert!(!st.has_outbox_capacity(1, 0), "outbox doit refuser la 65e trame malgre les credits");
        assert_eq!(st.outbox.len(), MAX_PACKET_QUEUE_ITEMS);

        // Limite octets (32 Mio)
        let mut st_bytes = SharedState::new(DemuxStreamConfig::default(), 1);
        let chunk_len = 8 * 1024 * 1024;
        for i in 0..4 {
            let pkt = PacketMessage::VideoPacket(VideoPacket {
                epoch: 1,
                pts_us: i,
                dts_us: Some(i),
                is_keyframe: true,
                discontinuity: i == 0,
                data: vec![0u8; chunk_len],
            });
            assert!(st_bytes.has_credit(1, chunk_len) && st_bytes.has_outbox_capacity(1, chunk_len));
            st_bytes.consume_credit(1, chunk_len);
            st_bytes.push_outbox(pkt);
        }
        st_bytes.add_credit(1, MAX_PACKET_QUEUE_ITEMS as u32, MAX_PACKET_QUEUE_BYTES as u32);
        assert!(st_bytes.has_credit(1, 1));
        assert!(!st_bytes.has_outbox_capacity(1, 1), "outbox doit refuser tout octet au-dela de 32 Mio");
        assert_eq!(st_bytes.outbox_bytes, MAX_PACKET_QUEUE_BYTES);
    }

    struct FailOnSeekReader<R> {
        inner: R,
        fail_seek: Arc<std::sync::atomic::AtomicBool>,
    }

    impl<R: Read> Read for FailOnSeekReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl<R: Seek> Seek for FailOnSeekReader<R> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            if self.fail_seek.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "seek failed"));
            }
            self.inner.seek(pos)
        }
    }

    struct HeldWriterSnapshot {
        outbox_len: usize,
        outbox_data_len: usize,
        outbox_bytes: usize,
        max_outbox_items: usize,
    }

    fn run_early_seek_with_held_writer<R: Read + Seek + Send + 'static>(
        demux: ActiveDemuxer<R>,
        config: DemuxStreamConfig,
        pending_seek: (u32, i64),
    ) -> (Result<(), ServeError>, Vec<PacketMessage>, HeldWriterSnapshot) {
        let shared = Arc::new((Mutex::new(SharedState::new(config, 1)), Condvar::new()));
        {
            let mut st = shared.0.lock().expect("lock");
            st.pending_seek = Some(pending_seek);
        }

        let shared_loop = Arc::clone(&shared);
        let loop_handle = thread::spawn(move || run_demux_loop(demux, 1, 0, &shared_loop));

        // Retient le thread d'ecriture jusqu'a ce que finish_with_terminal ait tourne.
        let snapshot = {
            let st = shared.0.lock().expect("lock");
            let (st, _) =
                shared.1.wait_timeout_while(st, Duration::from_secs(3), |s| !s.writer_stop).expect("wait writer_stop");
            assert!(st.writer_stop, "finish_with_terminal n'a pas ete atteint avant l'echeance");
            HeldWriterSnapshot {
                outbox_len: st.outbox.len(),
                outbox_data_len: st.outbox_data_len(),
                outbox_bytes: st.outbox_bytes,
                max_outbox_items: st.max_outbox_items(),
            }
        };

        let (mut pkt_r, pkt_w) = io::pipe().expect("pipe pkt");
        let writer_handle = spawn_writer(pkt_w, Arc::clone(&shared));

        let (tx, rx) = std::sync::mpsc::channel();
        let reader_handle = thread::spawn(move || {
            while let Ok(Some(msg)) = read_packet_message(&mut pkt_r) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });

        let loop_res = loop_handle.join().expect("join loop");
        writer_handle.join().expect("join writer");
        reader_handle.join().expect("join reader");

        let frames: Vec<PacketMessage> = rx.try_iter().collect();
        (loop_res, frames, snapshot)
    }

    #[test]
    fn early_seek_rejected_or_failed_with_held_writer_still_emits_hello_first() {
        // 1) Seek precoce refuse (epoch <= current_epoch) : Hello puis Cancel.
        {
            let mkv = crate::corpus_mkv::reference_mkv_h264();
            let demux = ActiveDemuxer::open(Container::Mkv, Cursor::new(mkv)).expect("open mkv");
            let (res, frames, snapshot) = run_early_seek_with_held_writer(demux, DemuxStreamConfig::default(), (1, 0));

            assert!(matches!(res, Err(ServeError::Unexpected(Kind::Seek))), "res inattendu: {res:?}");
            assert_eq!(snapshot.max_outbox_items, MAX_PACKET_QUEUE_ITEMS);
            assert!(snapshot.outbox_len <= snapshot.max_outbox_items);
            assert_eq!(snapshot.outbox_data_len, 0);
            assert_eq!(
                frames,
                vec![PacketMessage::Hello { role: Role::Analyze }, PacketMessage::Cancel { epoch: 1 }],
                "Hello doit sortir avant Cancel meme si le writer est retenu"
            );
            let mut session = PacketSession::new();
            for msg in &frames {
                session.receive(msg).unwrap_or_else(|e| panic!("sequence invalide ({e:?}): {frames:?}"));
            }
        }

        // 2) Seek precoce en echec (erreur I/O sur seek) : Hello puis Error.
        {
            let mkv = crate::corpus_mkv::reference_mkv_h264();
            let fail_seek = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader = FailOnSeekReader { inner: Cursor::new(mkv), fail_seek: Arc::clone(&fail_seek) };
            let demux = ActiveDemuxer::open(Container::Mkv, reader).expect("open mkv");
            fail_seek.store(true, std::sync::atomic::Ordering::SeqCst);

            let (res, frames, snapshot) =
                run_early_seek_with_held_writer(demux, DemuxStreamConfig::default(), (2, 5_000_000));

            assert!(res.is_ok(), "res inattendu: {res:?}");
            assert_eq!(snapshot.max_outbox_items, MAX_PACKET_QUEUE_ITEMS);
            assert!(snapshot.outbox_len <= snapshot.max_outbox_items);
            assert_eq!(snapshot.outbox_data_len, 0);
            assert_eq!(frames.len(), 2, "Hello puis Error attendus, recu: {frames:?}");
            assert_eq!(
                frames.first(),
                Some(&PacketMessage::Hello { role: Role::Analyze }),
                "Hello doit sortir avant Error meme si le writer est retenu: {frames:?}"
            );
            assert!(
                matches!(frames.get(1), Some(PacketMessage::Error { .. })),
                "Error attendu en 2e trame: {frames:?}"
            );
            let mut session = PacketSession::new();
            for msg in &frames {
                session.receive(msg).unwrap_or_else(|e| panic!("sequence invalide ({e:?}): {frames:?}"));
            }
        }
    }

    #[test]
    fn early_seek_with_max_queued_packets_one_stays_within_announced_bound() {
        let cfg = DemuxStreamConfig { max_queued_packets: 1, max_queued_bytes: MAX_PACKET_QUEUE_BYTES };

        // En regime normal, max_queued_packets = 1 n'accepte qu'une trame de donnees en file.
        {
            let mut st = SharedState::new(cfg, 1);
            assert_eq!(st.max_outbox_items(), CONTROL_RESERVE_ITEMS);
            assert!(st.has_outbox_capacity(1, 0));
            st.push_outbox(PacketMessage::Eos { epoch: 1 });
            assert_eq!(st.outbox_data_len(), 1);
            assert!(
                !st.has_outbox_capacity(1, 0),
                "une 2e trame de donnees doit etre refusee pour max_queued_packets=1"
            );
        }

        // 1) Hello en file + Seek precoce refuse (epoch <= current_epoch) : reserve de controle bornee a 2, 0 donnee.
        {
            let mkv = crate::corpus_mkv::reference_mkv_h264();
            let demux = ActiveDemuxer::open(Container::Mkv, Cursor::new(mkv)).expect("open mkv");
            let (res, frames, snapshot) = run_early_seek_with_held_writer(demux, cfg, (1, 0));

            assert!(matches!(res, Err(ServeError::Unexpected(Kind::Seek))), "res inattendu: {res:?}");
            assert_eq!(snapshot.max_outbox_items, CONTROL_RESERVE_ITEMS);
            assert!(
                snapshot.outbox_len <= snapshot.max_outbox_items,
                "outbox ({}) depasse la borne annoncee ({})",
                snapshot.outbox_len,
                snapshot.max_outbox_items
            );
            assert_eq!(snapshot.outbox_data_len, 0);
            assert_eq!(snapshot.outbox_bytes, 0);
            assert_eq!(frames, vec![PacketMessage::Hello { role: Role::Analyze }, PacketMessage::Cancel { epoch: 1 }]);
            let mut session = PacketSession::new();
            for msg in &frames {
                session.receive(msg).unwrap_or_else(|e| panic!("sequence invalide ({e:?}): {frames:?}"));
            }
        }

        // 2) Hello en file + Seek precoce en echec (erreur I/O sur seek) : reserve de controle bornee a 2, 0 donnee.
        {
            let mkv = crate::corpus_mkv::reference_mkv_h264();
            let fail_seek = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader = FailOnSeekReader { inner: Cursor::new(mkv), fail_seek: Arc::clone(&fail_seek) };
            let demux = ActiveDemuxer::open(Container::Mkv, reader).expect("open mkv");
            fail_seek.store(true, std::sync::atomic::Ordering::SeqCst);

            let (res, frames, snapshot) = run_early_seek_with_held_writer(demux, cfg, (2, 5_000_000));

            assert!(res.is_ok(), "res inattendu: {res:?}");
            assert_eq!(snapshot.max_outbox_items, CONTROL_RESERVE_ITEMS);
            assert!(
                snapshot.outbox_len <= snapshot.max_outbox_items,
                "outbox ({}) depasse la borne annoncee ({})",
                snapshot.outbox_len,
                snapshot.max_outbox_items
            );
            assert_eq!(snapshot.outbox_data_len, 0);
            assert_eq!(snapshot.outbox_bytes, 0);
            assert_eq!(frames.len(), 2);
            assert_eq!(frames.first(), Some(&PacketMessage::Hello { role: Role::Analyze }));
            assert!(matches!(frames.get(1), Some(PacketMessage::Error { .. })));
            let mut session = PacketSession::new();
            for msg in &frames {
                session.receive(msg).unwrap_or_else(|e| panic!("sequence invalide ({e:?}): {frames:?}"));
            }
        }
    }
}
