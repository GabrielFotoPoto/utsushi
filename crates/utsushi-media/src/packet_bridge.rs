//! Pont dans `utsushi-decode` entre le canal de paquets v1 (`utsushi-analyze` -> `utsushi-decode`)
//! et le tube de contrôle GPU `utsushi-ipc` v3 (`utsushi-app` <-> `utsushi-decode`), sous-lot F.2d.2.
//!
//! - Reçoit les commandes v3 sur l'entrée standard (`Hello`, `Open`, `Seek`, `Step`, `Stats`, `FrameRelease`, `Rate`).
//! - Lit les paquets v1 depuis un tube OS dédié (`FILE_TYPE_PIPE` adopté depuis `Open.file_handle` en mode
//!   `--packet-ipc`, ou flux injecté dans les tests) dans un thread dédié avec file bornée (<= 64 trames, <= 32 Mio)
//!   et revalidation NALU avant allocation.
//! - Décode sur GPU D3D11 NV12 sans retour CPU (D2), filtre les trames HEVC `RASL_N`/`RASL_R` (NAL 8/9)
//!   post-`CRA` (NAL 21) au seek, rejette les images `pts < target_us` en `SeekMode::Precise` (C3),
//!   gère `Step` (C66-C69) et répond `video_bitrate_bps = 0` à `Stats` (C75).
//! - Zéro `unsafe`.

use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PacketError, PacketMessage, PacketSession,
    nal_length_size_from_codec_private, read_packet_message_with_scratch_budget, write_packet_message,
};
use utsushi_ipc::{Codec, ErrorCode, Message, PixelFormat, PoolInit, Role, read_message, write_message};

use crate::annexb::{CodecConfig, HevcOpenGopFilter};
use crate::decoder::{Exit, POOL_SLOTS, discard_threshold};
use crate::error::Fail;
use crate::gpu::Gpu;
use crate::handle_stream::take_handed_pipe;
use crate::mft::{MftDecoder, RawGpuFrame};

/// Configuration du pont v1 <-> v3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeConfig {
    /// LUID de l'adaptateur GPU du principal (C12).
    pub luid: u64,
    /// Dossier d'installation de l'extension Store HEVC pré-vérifié hors AppContainer (re-vérifié côté fils).
    pub hevc_store_dir: Option<PathBuf>,
}

enum ControlInput {
    Message(Message),
    Closed,
}

struct BridgeShared {
    control_queue: VecDeque<ControlInput>,
    packet_queue: VecDeque<PacketMessage>,
    queued_items: usize,
    queued_bytes: usize,
    packet_err: Option<PacketError>,
    packet_eof: bool,
    stopped: bool,
}

impl BridgeShared {
    fn new() -> Self {
        Self {
            control_queue: VecDeque::new(),
            packet_queue: VecDeque::with_capacity(MAX_PACKET_QUEUE_ITEMS),
            queued_items: 0,
            queued_bytes: 0,
            packet_err: None,
            packet_eof: false,
            stopped: false,
        }
    }
}

fn spawn_control_reader(mut input: impl Read + Send + 'static, shared: Arc<(Mutex<BridgeShared>, Condvar)>) {
    thread::spawn(move || {
        loop {
            let item = match read_message(&mut input) {
                Ok(Some(msg)) => ControlInput::Message(msg),
                Ok(None) | Err(_) => ControlInput::Closed,
            };
            let closed = matches!(item, ControlInput::Closed);
            let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if st.stopped {
                return;
            }
            st.control_queue.push_back(item);
            shared.1.notify_one();
            if closed {
                return;
            }
        }
    });
}

fn spawn_packet_reader(input: impl Read + Send + 'static, shared: Arc<(Mutex<BridgeShared>, Condvar)>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut scratch = Vec::with_capacity(MAX_VIDEO_PACKET_LEN);
        let mut nal_length_size = None;
        loop {
            if shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped {
                return;
            }
            let budget = || {
                let st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                (
                    MAX_PACKET_QUEUE_ITEMS.saturating_sub(st.queued_items),
                    MAX_PACKET_QUEUE_BYTES.saturating_sub(st.queued_bytes),
                )
            };
            match read_packet_message_with_scratch_budget(&mut reader, &mut scratch, budget, nal_length_size) {
                Ok(Some(msg)) => {
                    if let PacketMessage::StreamInit(ref init) = msg {
                        nal_length_size = nal_length_size_from_codec_private(init.codec, &init.codec_private);
                    } else if matches!(msg, PacketMessage::Cancel { .. }) {
                        nal_length_size = None;
                    }
                    let bytes = msg.queued_bytes();
                    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    if st.stopped {
                        return;
                    }
                    st.queued_items = st.queued_items.saturating_add(1);
                    st.queued_bytes = st.queued_bytes.saturating_add(bytes);
                    st.packet_queue.push_back(msg);
                    shared.1.notify_one();
                }
                Ok(None) => {
                    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.packet_eof = true;
                    shared.1.notify_one();
                    return;
                }
                Err(err) => {
                    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.packet_err = Some(err);
                    shared.1.notify_one();
                    return;
                }
            }
        }
    });
}

/// Lance le pont v1 <-> v3 sur `stdin`/`stdout` : la poignée de tube du canal de paquets v1
/// est adoptée depuis `Open.file_handle` (`FILE_TYPE_PIPE`).
pub fn run_bridge_stdio(
    config: BridgeConfig,
    diag: Option<&Path>,
    control_in: impl Read + Send + 'static,
    control_out: &mut impl Write,
) -> Result<(), Exit> {
    run_bridge_core::<std::fs::File, std::io::Sink>(config, diag, control_in, control_out, None, None)
}

/// Variante injectable pour les tests : utilise `packet_in` (et optionnellement `packet_out` pour
/// les messages retour `Hello` + `Credit`) au lieu d'adopter `Open.file_handle`.
pub fn run_bridge_with_channel<PI, PO>(
    config: BridgeConfig,
    diag: Option<&Path>,
    control_in: impl Read + Send + 'static,
    control_out: &mut impl Write,
    packet_in: PI,
    packet_out: Option<PO>,
) -> Result<(), Exit>
where
    PI: Read + Send + 'static,
    PO: Write + Send + 'static,
{
    run_bridge_core(config, diag, control_in, control_out, Some(packet_in), packet_out)
}

fn run_bridge_core<PI, PO>(
    config: BridgeConfig,
    diag: Option<&Path>,
    control_in: impl Read + Send + 'static,
    control_out: &mut impl Write,
    injected_packet_in: Option<PI>,
    packet_out: Option<PO>,
) -> Result<(), Exit>
where
    PI: Read + Send + 'static,
    PO: Write + Send + 'static,
{
    let shared = Arc::new((Mutex::new(BridgeShared::new()), Condvar::new()));
    spawn_control_reader(control_in, Arc::clone(&shared));

    let mut bridge =
        Bridge { config, control_out, shared: Arc::clone(&shared), injected_packet_in, packet_out, active: None };

    let result = bridge.serve();
    shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
    shared.1.notify_all();

    if let Err(Exit::Failed(fail)) = &result {
        #[cfg(feature = "dev-diag")]
        if let Some(path) = diag {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{fail}");
            }
        }
        #[cfg(not(feature = "dev-diag"))]
        let _ = diag;
        let _ = write_message(bridge.control_out, &Message::Error { code: fail.code });
    }

    // Libère MFT, textures en attente et pool avant Gpu.
    drop(bridge.active.take());
    result
}

/// État actif après `Open` et `PoolInit`. L'ordre des champs garantit la libération :
/// textures en attente -> MFT (et son pool) -> GPU.
struct ActiveBridge {
    pending_frames: VecDeque<RawGpuFrame>,
    mft: MftDecoder,
    gpu: Gpu,
    codec: Codec,
    width: u32,
    height: u32,
    codec_config: CodecConfig,
    packet_session: PacketSession,
    hevc_filter: HevcOpenGopFilter,
    epoch: u32,
    discard_before_us: i64,
    free: [bool; POOL_SLOTS],
    fence_value: u64,
    budget: Option<u32>,
    awaiting_epoch_init: bool,
    eos_received: bool,
    eos_sent: bool,
    need_params: bool,
    last_pts_us: Option<i64>,
}

impl ActiveBridge {
    fn first_free_slot(&self) -> Option<usize> {
        self.free.iter().position(|free| *free)
    }

    fn can_emit_frame(&self) -> bool {
        !self.pending_frames.is_empty() && self.first_free_slot().is_some() && self.budget != Some(0)
    }

    fn can_emit_eos(&self) -> bool {
        self.eos_received && !self.eos_sent && self.pending_frames.is_empty() && self.budget != Some(0)
    }

    fn can_pull_packet(&self) -> bool {
        if self.awaiting_epoch_init {
            return true;
        }
        !self.eos_received
            && self.pending_frames.is_empty()
            && self.first_free_slot().is_some()
            && self.budget != Some(0)
    }

    fn check_monotonic_pts(&mut self, frames: &[RawGpuFrame]) -> Result<(), Fail> {
        for frame in frames {
            if let Some(prev) = self.last_pts_us
                && frame.pts_us < prev
            {
                return Err(Fail::new(ErrorCode::CorruptMedia, "pts inversion"));
            }
            self.last_pts_us = Some(frame.pts_us);
        }
        Ok(())
    }
}

enum NextAction {
    Control(ControlInput),
    EmitFrame,
    EmitEos,
    Packet(PacketMessage, usize),
    PacketErr(PacketError),
    PacketEof,
}

struct Bridge<'a, W: Write, PI: Read + Send + 'static, PO: Write + Send + 'static> {
    config: BridgeConfig,
    control_out: &'a mut W,
    shared: Arc<(Mutex<BridgeShared>, Condvar)>,
    injected_packet_in: Option<PI>,
    packet_out: Option<PO>,
    active: Option<ActiveBridge>,
}

impl<W: Write, PI: Read + Send + 'static, PO: Write + Send + 'static> Bridge<'_, W, PI, PO> {
    fn send_control(&mut self, msg: &Message) -> Result<(), Exit> {
        write_message(self.control_out, msg).map(drop).map_err(|_| Exit::PrincipalGone)
    }

    fn send_packet_back(&mut self, msg: &PacketMessage) {
        if let Some(out) = self.packet_out.as_mut() {
            let _ = write_packet_message(out, msg);
            let _ = out.flush();
        }
    }

    fn recv_control_blocking(&mut self) -> Result<ControlInput, Exit> {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(item) = st.control_queue.pop_front() {
                return Ok(item);
            }
            st = self.shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn serve(&mut self) -> Result<(), Exit> {
        // 1. Poignée de main v3
        match self.recv_control_blocking()? {
            ControlInput::Message(Message::Hello { role: Role::Main }) => {}
            ControlInput::Message(_) => return Err(Fail::new(ErrorCode::Internal, "handshake expected").into()),
            ControlInput::Closed => return Err(Exit::PrincipalGone),
        }
        self.send_control(&Message::Hello { role: Role::Decode })?;

        // 2. Attente de l'unique Open
        let (open_epoch, file_handle, start_us) = match self.recv_control_blocking()? {
            ControlInput::Message(Message::Open { epoch, file_handle, start_us }) => (epoch, file_handle, start_us),
            ControlInput::Message(Message::Rate { .. }) => {
                return Err(Fail::new(ErrorCode::NotSupported, "reserved message").into());
            }
            ControlInput::Message(_) => return Err(Fail::new(ErrorCode::Internal, "open expected").into()),
            ControlInput::Closed => return Err(Exit::PrincipalGone),
        };

        self.open_session(open_epoch, file_handle, start_us)?;

        // 3. Boucle principale (contrôle v3 prioritaire, livraison GPU, lecture paquets v1)
        loop {
            let action = self.next_action();
            match action {
                NextAction::Control(ControlInput::Closed) => return Err(Exit::PrincipalGone),
                NextAction::Control(ControlInput::Message(msg)) => self.handle_control(msg)?,
                NextAction::EmitFrame => self.emit_one_frame()?,
                NextAction::EmitEos => {
                    let epoch = self.active.as_ref().map(|a| a.epoch).unwrap_or(0);
                    if let Some(active) = self.active.as_mut() {
                        active.eos_sent = true;
                        active.budget = None;
                    }
                    self.send_control(&Message::Eos { epoch })?;
                }
                NextAction::Packet(msg, bytes) => self.handle_packet(msg, bytes)?,
                NextAction::PacketErr(err) => {
                    let code = err.to_error_code();
                    self.send_packet_back(&PacketMessage::Error { code });
                    return Err(Fail::new(code, "packet read").into());
                }
                NextAction::PacketEof => {
                    // Si le flux paquets se ferme avant Eos sur une époque active, on signale une erreur.
                    let need_eos = self.active.as_ref().is_some_and(|a| !a.eos_received);
                    if need_eos {
                        return Err(Fail::new(ErrorCode::CorruptMedia, "packet channel closed before eos").into());
                    }
                }
            }
        }
    }

    fn open_session(&mut self, epoch: u32, file_handle: u64, start_us: i64) -> Result<(), Exit> {
        if let Some(packet_in) = self.injected_packet_in.take() {
            spawn_packet_reader(packet_in, Arc::clone(&self.shared));
        } else {
            let pipe_file = take_handed_pipe(file_handle)?;
            spawn_packet_reader(pipe_file, Arc::clone(&self.shared));
        }

        let gpu = Gpu::new(self.config.luid)?;
        self.send_packet_back(&PacketMessage::Hello { role: Role::Decode });

        let mut packet_session = PacketSession::new();
        // Attend Hello(Analyze) puis StreamInit(epoch) sur le canal v1 tout en surveillant le contrôle v3.
        let init = loop {
            let ev = {
                let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(ctrl) = st.control_queue.pop_front() {
                        break NextAction::Control(ctrl);
                    }
                    if let Some(err) = st.packet_err.take() {
                        break NextAction::PacketErr(err);
                    }
                    if let Some(pkt) = st.packet_queue.pop_front() {
                        let bytes = pkt.queued_bytes();
                        st.queued_items = st.queued_items.saturating_sub(1);
                        st.queued_bytes = st.queued_bytes.saturating_sub(bytes);
                        break NextAction::Packet(pkt, bytes);
                    }
                    if st.packet_eof {
                        break NextAction::PacketEof;
                    }
                    st = self.shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            match ev {
                NextAction::Control(ControlInput::Closed) => return Err(Exit::PrincipalGone),
                NextAction::Control(ControlInput::Message(Message::Rate { .. })) => {
                    return Err(Fail::new(ErrorCode::NotSupported, "reserved message").into());
                }
                NextAction::Control(ControlInput::Message(_)) => {
                    return Err(Fail::new(ErrorCode::Internal, "control before pool init").into());
                }
                NextAction::PacketErr(err) => {
                    let code = err.to_error_code();
                    self.send_packet_back(&PacketMessage::Error { code });
                    return Err(Fail::new(code, "packet init read").into());
                }
                NextAction::PacketEof => {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "packet channel closed before init").into());
                }
                NextAction::Packet(msg, bytes) => {
                    packet_session.receive(&msg).map_err(|e| Fail::new(e.to_error_code(), "packet init session"))?;
                    match msg {
                        PacketMessage::Hello { .. } => {}
                        PacketMessage::StreamInit(init) => {
                            if init.epoch != epoch {
                                return Err(Fail::new(ErrorCode::CorruptMedia, "initial stream epoch mismatch").into());
                            }
                            if bytes > 0 {
                                self.send_packet_back(&PacketMessage::Credit {
                                    epoch: init.epoch,
                                    packets: 1,
                                    bytes: bytes as u32,
                                });
                            }
                            break init;
                        }
                        PacketMessage::Error { code } => return Err(Fail::new(code, "packet peer error").into()),
                        PacketMessage::Cancel { .. } => {
                            return Err(Fail::new(ErrorCode::CorruptMedia, "cancelled before init").into());
                        }
                        _ => return Err(Fail::new(ErrorCode::CorruptMedia, "unexpected packet before init").into()),
                    }
                }
                NextAction::EmitFrame | NextAction::EmitEos => unreachable!(),
            }
        };

        let codec_config = CodecConfig::parse(init.codec, &init.codec_private)?;
        let mft = MftDecoder::open_with_store_dir(
            &gpu,
            init.codec,
            init.width,
            init.height,
            self.config.hevc_store_dir.as_deref(),
        )?;
        let pool_init = PoolInit {
            epoch,
            luid: gpu.luid(),
            width: mft.pool().width,
            height: mft.pool().height,
            matrix: init.matrix,
            full_range: init.full_range,
            pixel_format: PixelFormat::Nv12,
            sar: init.sar,
            rotation: init.rotation,
            handles: mft.pool().handle_values(),
            fence: mft.pool().fence_handle_value(),
            decoder: mft.friendly_name().to_string(),
        };
        let message = Message::PoolInit(pool_init);
        message.validate().map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "pool announcement out of bounds"))?;
        self.send_control(&message)?;

        self.active = Some(ActiveBridge {
            pending_frames: VecDeque::new(),
            mft,
            gpu,
            codec: init.codec,
            width: init.width,
            height: init.height,
            codec_config,
            packet_session,
            hevc_filter: HevcOpenGopFilter::new(),
            epoch,
            discard_before_us: start_us,
            free: [true; POOL_SLOTS],
            fence_value: 0,
            budget: None,
            awaiting_epoch_init: false,
            eos_received: false,
            eos_sent: false,
            need_params: true,
            last_pts_us: None,
        });
        Ok(())
    }

    fn next_action(&self) -> NextAction {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(ctrl) = st.control_queue.pop_front() {
                return NextAction::Control(ctrl);
            }
            if let Some(active) = self.active.as_ref() {
                if active.can_emit_frame() {
                    return NextAction::EmitFrame;
                }
                if active.can_emit_eos() {
                    return NextAction::EmitEos;
                }
                if active.can_pull_packet() {
                    if let Some(err) = st.packet_err.take() {
                        return NextAction::PacketErr(err);
                    }
                    if let Some(msg) = st.packet_queue.pop_front() {
                        let bytes = msg.queued_bytes();
                        st.queued_items = st.queued_items.saturating_sub(1);
                        st.queued_bytes = st.queued_bytes.saturating_sub(bytes);
                        return NextAction::Packet(msg, bytes);
                    }
                    if st.packet_eof {
                        return NextAction::PacketEof;
                    }
                }
            }
            st = self.shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn handle_control(&mut self, msg: Message) -> Result<(), Exit> {
        match msg {
            Message::Open { .. } => Err(Fail::new(ErrorCode::Internal, "open after the first open").into()),
            Message::Rate { .. } => Err(Fail::new(ErrorCode::NotSupported, "reserved message").into()),
            Message::Seek { epoch, mode, target_us } => {
                let Some(active) = self.active.as_mut() else {
                    return Err(Fail::new(ErrorCode::Internal, "seek before open").into());
                };
                if epoch <= active.epoch {
                    return Err(Fail::new(ErrorCode::Internal, "seek epoch does not increase").into());
                }
                active.pending_frames.clear();
                active.free = [true; POOL_SLOTS];
                active.epoch = epoch;
                active.discard_before_us = discard_threshold(mode, target_us);
                active.budget = None;
                active.awaiting_epoch_init = true;
                active.eos_received = false;
                active.eos_sent = false;
                active.need_params = true;
                active.last_pts_us = None;
                active.hevc_filter.on_discontinuity();
                Ok(())
            }
            Message::Step { epoch } => {
                let Some(active) = self.active.as_mut() else {
                    return Err(Fail::new(ErrorCode::Internal, "step before open").into());
                };
                if epoch != active.epoch {
                    return Err(Fail::new(ErrorCode::Internal, "step epoch mismatch").into());
                }
                if !active.eos_sent {
                    active.budget = Some(active.budget.unwrap_or(0).saturating_add(1));
                }
                Ok(())
            }
            Message::Stats { epoch } => {
                let Some(active) = self.active.as_ref() else {
                    return Err(Fail::new(ErrorCode::Internal, "stats before open").into());
                };
                if epoch != active.epoch {
                    return Err(Fail::new(ErrorCode::Internal, "stats epoch mismatch").into());
                }
                // C75 / décision Q2 du 2026-12-15 : débit inconnu sur MKV/MOV = 0.
                self.send_control(&Message::StatsReply { epoch, video_bitrate_bps: 0 })
            }
            Message::FrameRelease { epoch, slot, .. } => {
                if let Some(active) = self.active.as_mut().filter(|a| a.epoch == epoch) {
                    let free = active
                        .free
                        .get_mut(slot as usize)
                        .ok_or_else(|| Fail::new(ErrorCode::Internal, "release outside the pool"))?;
                    *free = true;
                }
                Ok(())
            }
            _ => Err(Fail::new(ErrorCode::Internal, "unexpected message").into()),
        }
    }

    fn emit_one_frame(&mut self) -> Result<(), Exit> {
        let message = {
            let Some(active) = self.active.as_mut() else {
                return Ok(());
            };
            let Some(frame) = active.pending_frames.pop_front() else {
                return Ok(());
            };
            if frame.pts_us < active.discard_before_us {
                return Ok(());
            }
            let slot = active.first_free_slot().ok_or_else(|| Fail::new(ErrorCode::Internal, "no free slot"))?;
            active.fence_value = active.fence_value.saturating_add(1);
            let fence_val = active.fence_value;
            active.mft.copy_raw_frame(&active.gpu, &frame, slot, fence_val)?;
            active.free[slot] = false;
            if let Some(remaining) = active.budget.as_mut() {
                *remaining = remaining.saturating_sub(1);
            }
            Message::FrameReady { epoch: active.epoch, slot: slot as u32, fence_val, pts_us: frame.pts_us }
        };
        self.send_control(&message)
    }

    fn handle_packet(&mut self, msg: PacketMessage, bytes: usize) -> Result<(), Exit> {
        let credit_epoch = match &msg {
            PacketMessage::StreamInit(i) => Some(i.epoch),
            PacketMessage::VideoPacket(p) => Some(p.epoch),
            _ => None,
        };
        if let Some(ep) = credit_epoch
            && bytes > 0
        {
            self.send_packet_back(&PacketMessage::Credit { epoch: ep, packets: 1, bytes: bytes as u32 });
        }

        let Some(active) = self.active.as_mut() else {
            return Err(Fail::new(ErrorCode::Internal, "packet without active session").into());
        };

        active.packet_session.receive(&msg).map_err(|e| Fail::new(e.to_error_code(), "packet session"))?;

        match msg {
            PacketMessage::StreamInit(init) => {
                if init.epoch < active.epoch {
                    return Ok(());
                }
                if init.epoch > active.epoch {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "stream init future epoch").into());
                }
                if init.codec != active.codec || init.width != active.width || init.height != active.height {
                    return Err(Fail::new(ErrorCode::UnsupportedFormat, "stream parameters changed").into());
                }
                let codec_config = CodecConfig::parse(init.codec, &init.codec_private)?;
                active.mft.reset_for_seek_fixed_pool(&active.gpu)?;
                active.codec_config = codec_config;
                active.awaiting_epoch_init = false;
                active.need_params = true;
                active.last_pts_us = None;
                active.hevc_filter.on_discontinuity();
                Ok(())
            }
            PacketMessage::VideoPacket(pkt) => {
                if pkt.epoch < active.epoch || active.awaiting_epoch_init {
                    return Ok(());
                }
                if pkt.epoch > active.epoch {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "packet future epoch").into());
                }
                if pkt.discontinuity {
                    active.hevc_filter.on_discontinuity();
                }
                let prepend = active.need_params || pkt.is_keyframe || pkt.discontinuity;
                let Some(annexb) =
                    active.hevc_filter.filter_packet_to_annexb(&active.codec_config, &pkt.data, prepend)?
                else {
                    return Ok(());
                };
                let frames = active.mft.push_packet_raw(&active.gpu, &annexb, pkt.pts_us)?;
                active.need_params = false;
                active.check_monotonic_pts(&frames)?;
                for f in frames {
                    if f.pts_us >= active.discard_before_us {
                        active.pending_frames.push_back(f);
                    }
                }
                Ok(())
            }
            PacketMessage::Eos { epoch } => {
                if epoch < active.epoch || active.awaiting_epoch_init {
                    return Ok(());
                }
                if epoch > active.epoch {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "eos future epoch").into());
                }
                let frames = active.mft.drain_raw(&active.gpu)?;
                active.check_monotonic_pts(&frames)?;
                for f in frames {
                    if f.pts_us >= active.discard_before_us {
                        active.pending_frames.push_back(f);
                    }
                }
                active.eos_received = true;
                Ok(())
            }
            PacketMessage::Cancel { .. } => {
                active.pending_frames.clear();
                Err(Exit::PrincipalGone)
            }
            PacketMessage::Error { code } => Err(Fail::new(code, "packet peer error").into()),
            PacketMessage::Hello { .. } | PacketMessage::Credit { .. } => {
                Err(Fail::new(ErrorCode::CorruptMedia, "unexpected packet message").into())
            }
        }
    }
}
