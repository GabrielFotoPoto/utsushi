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
use std::time::{Duration, Instant};

use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PacketError, PacketMessage, PacketSession,
    StreamInit, nal_length_size_from_codec_private, read_packet_message_with_scratch_budget, write_packet_message,
};
use utsushi_ipc::{Codec, ErrorCode, Message, PoolInit, Role, read_message, write_message};

use crate::annexb::{CodecConfig, HevcOpenGopFilter};
use crate::decoder::{Exit, POOL_SLOTS, discard_threshold};
use crate::error::Fail;
use crate::gpu::Gpu;
use crate::mft::MftDecoder;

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

struct QueuedPacket {
    msg: PacketMessage,
    bytes: usize,
    received_at: Instant,
}

/// Indique si une erreur du lecteur de paquets correspond à la fermeture ou la rupture du canal
/// par le pair (sans trame invalide reçue), distincte d'une corruption du média (CF2d.3-3).
fn is_peer_channel_closed(err: &PacketError) -> bool {
    matches!(
        err,
        PacketError::Closed
            | PacketError::Io(
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::UnexpectedEof
            )
    )
}

fn is_before_epoch(msg: &PacketMessage, epoch: u32) -> bool {
    match msg {
        PacketMessage::VideoPacket(pkt) => pkt.epoch < epoch,
        PacketMessage::StreamInit(init) => init.epoch < epoch,
        PacketMessage::Eos { epoch: eos_epoch } => *eos_epoch < epoch,
        _ => false,
    }
}

fn is_counted_packet(msg: &PacketMessage) -> bool {
    matches!(msg, PacketMessage::StreamInit(_) | PacketMessage::VideoPacket(_))
}

/// Borne stricte sur les trames de contrôle v1 (`Hello`, `Cancel`, `Eos`, `Error`) en attente en file.
const MAX_CONTROL_QUEUE_ITEMS: usize = 8;

fn packet_message_epoch(msg: &PacketMessage) -> Option<u32> {
    match msg {
        PacketMessage::StreamInit(init) => Some(init.epoch),
        PacketMessage::VideoPacket(pkt) => Some(pkt.epoch),
        PacketMessage::Eos { epoch } => Some(*epoch),
        PacketMessage::Hello { .. }
        | PacketMessage::Credit { .. }
        | PacketMessage::Cancel { .. }
        | PacketMessage::Error { .. } => None,
    }
}

struct BridgeShared {
    control_queue: VecDeque<ControlInput>,
    packet_queue: VecDeque<QueuedPacket>,
    queued_items: usize,
    queued_bytes: usize,
    packet_err: Option<PacketError>,
    packet_eof: bool,
    stopped: bool,
    /// Plus petite époque encore utile : un message d'une époque antérieure (avant le dernier `Seek`) est écarté à
    /// la lecture, sans entrer dans la file ni rendre de crédit.
    min_epoch: u32,
    /// Messages et octets écartés depuis le dernier `Seek` (bornés comme la file : un producteur ne peut pas en
    /// envoyer plus que sa fenêtre de crédit d'avant le `Seek`).
    stale_items: usize,
    stale_bytes: usize,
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
            min_epoch: 0,
            stale_items: 0,
            stale_bytes: 0,
        }
    }

    /// Range un message lu sur le tube : écarté s'il vient d'une époque abandonnée par un `Seek` (jamais décodé, ni
    /// compté ni crédité), sinon compté dans la file bornée (trames de données) ou limité (trames de contrôle).
    fn admit(&mut self, msg: PacketMessage, bytes: usize) -> Result<(), PacketError> {
        if self.is_stale(&msg) {
            return self.note_stale(bytes);
        }
        if is_counted_packet(&msg) {
            self.queued_items = self.queued_items.saturating_add(1);
            self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        } else if self.packet_queue.len().saturating_sub(self.queued_items) >= MAX_CONTROL_QUEUE_ITEMS {
            return Err(PacketError::QueueLimitExceeded {
                queued_packets: self.packet_queue.len(),
                queued_bytes: self.queued_bytes,
            });
        }
        self.packet_queue.push_back(QueuedPacket { msg, bytes, received_at: Instant::now() });
        Ok(())
    }

    /// Vrai si `msg` appartient à une époque abandonnée par un `Seek`.
    fn is_stale(&self, msg: &PacketMessage) -> bool {
        is_before_epoch(msg, self.min_epoch)
    }

    /// Note un message écarté ; refuse (`QueueLimitExceeded`) un producteur qui en envoie plus que la capacité de la
    /// file depuis le dernier `Seek`, ce que son crédit d'avant le `Seek` ne permettait pas.
    fn note_stale(&mut self, bytes: usize) -> Result<(), PacketError> {
        self.stale_items = self.stale_items.saturating_add(1);
        self.stale_bytes = self.stale_bytes.saturating_add(bytes);
        if self.stale_items > MAX_PACKET_QUEUE_ITEMS || self.stale_bytes > MAX_PACKET_QUEUE_BYTES {
            return Err(PacketError::QueueLimitExceeded {
                queued_packets: self.stale_items,
                queued_bytes: self.stale_bytes,
            });
        }
        Ok(())
    }

    /// Fenêtre de crédit `(paquets, octets)` à ouvrir au producteur pour l'époque `epoch` d'un `Seek`.
    ///
    /// Les messages d'une époque antérieure encore en file sont écartés d'abord, et ceux qui arriveront encore du
    /// tube le seront à la lecture (`min_epoch`) : ils ne seront jamais décodés, n'occupent aucune place et ne
    /// rendent aucun crédit. La fenêtre est donc exactement la place libre de la file, sans compter deux fois.
    /// Sans cela, elle était nulle quand la file était pleine, et le producteur ne recevait en retour que les octets
    /// de ces paquets : plus petits que l'image clé de la cible, ils laissaient le canal muet jusqu'au délai de
    /// silence (`CorruptMedia`, « fichier abîmé »).
    /// `released_deferred_bytes` : octets du `StreamInit` différé que ce `Seek` libère (compté une fois).
    fn seek_window(&mut self, epoch: u32, released_deferred_bytes: Option<usize>) -> (usize, usize) {
        self.min_epoch = epoch;
        self.stale_items = 0;
        self.stale_bytes = 0;
        let mut kept = VecDeque::with_capacity(self.packet_queue.len());
        for queued in self.packet_queue.drain(..) {
            if !is_before_epoch(&queued.msg, epoch) {
                kept.push_back(queued);
            } else if is_counted_packet(&queued.msg) {
                self.queued_items = self.queued_items.saturating_sub(1);
                self.queued_bytes = self.queued_bytes.saturating_sub(queued.bytes);
            }
        }
        self.packet_queue = kept;
        if let Some(released_bytes) = released_deferred_bytes {
            self.queued_items = self.queued_items.saturating_sub(1);
            self.queued_bytes = self.queued_bytes.saturating_sub(released_bytes);
        }
        (
            MAX_PACKET_QUEUE_ITEMS.saturating_sub(self.queued_items),
            MAX_PACKET_QUEUE_BYTES.saturating_sub(self.queued_bytes),
        )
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
        let mut last_stream_init_epoch: Option<u32> = None;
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
                        if let Some(prev) = last_stream_init_epoch
                            && init.epoch <= prev
                        {
                            let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            if !st.stopped {
                                st.packet_err =
                                    Some(PacketError::EpochNotIncreasing { current: prev, got: init.epoch });
                                shared.1.notify_one();
                            }
                            return;
                        }
                        last_stream_init_epoch = Some(init.epoch);
                        nal_length_size = nal_length_size_from_codec_private(init.codec, &init.codec_private);
                    } else if matches!(msg, PacketMessage::Cancel { .. }) {
                        nal_length_size = None;
                    }
                    let bytes = msg.queued_bytes();
                    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    if st.stopped {
                        return;
                    }
                    if let Err(err) = st.admit(msg, bytes) {
                        st.packet_err = Some(err);
                        shared.1.notify_one();
                        return;
                    }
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

    let mut bridge = Bridge {
        config,
        control_out,
        shared: Arc::clone(&shared),
        injected_packet_in,
        packet_out,
        handed_packet_out: None,
        active: None,
    };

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

/// Délai borné d'attente du `Seek` v3 correspondant lorsqu'un `StreamInit` d'époque future
/// arrive avant lui sur le tube de paquets v1 (les deux tubes OS sont indépendants).
const FUTURE_EPOCH_TIMEOUT: Duration = Duration::from_secs(2);

/// Délai borné de silence sur le canal de paquets v1 pendant l'initialisation (`open_session`) ou
/// après un `Seek` (`awaiting_epoch_init`) : couvre le budget `probe` de 10 s du producteur réel
/// (disque lent / antivirus / gros MKV) tout en restant strictement inférieur à `NoFrame` (20 s).
const PACKET_INIT_IDLE_TIMEOUT: Duration = Duration::from_secs(12);

/// Délai borné de silence entre deux paquets vidéo v1 en lecture active (hors pause et hors init) :
/// bien inférieur à `NoFrame` (20 s) pour détecter rapidement un canal muet.
const PACKET_IDLE_TIMEOUT: Duration = Duration::from_secs(4);

struct DeferredStreamInit {
    init: StreamInit,
    bytes: usize,
    received_at: Instant,
}

/// État actif après `Open` et `PoolInit`. L'ordre des champs garantit la libération :
/// MFT (et son pool) -> GPU.
struct ActiveBridge {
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
    slot_fences: [Option<u64>; POOL_SLOTS],
    fence_value: u64,
    budget: Option<u32>,
    awaiting_epoch_init: bool,
    deferred_init: Option<DeferredStreamInit>,
    packet_wait_since: Option<Instant>,
    retry_packet: Option<(Vec<u8>, i64)>,
    has_mft_output: bool,
    draining: bool,
    eos_received: bool,
    eos_sent: bool,
    need_params: bool,
    last_pts_us: Option<i64>,
}

impl ActiveBridge {
    fn first_free_slot(&self) -> Option<usize> {
        self.slot_fences.iter().position(Option::is_none)
    }

    fn can_pull_output(&self) -> bool {
        (self.has_mft_output || self.draining) && self.first_free_slot().is_some() && self.budget != Some(0)
    }

    fn can_emit_eos(&self) -> bool {
        self.eos_received && !self.eos_sent && !self.has_mft_output && !self.draining && self.budget != Some(0)
    }

    fn can_retry_packet(&self) -> bool {
        self.retry_packet.is_some()
            && !self.has_mft_output
            && !self.draining
            && self.first_free_slot().is_some()
            && self.budget != Some(0)
    }

    fn can_pull_packet(&self) -> bool {
        if self.deferred_init.is_some() {
            return false;
        }
        if self.awaiting_epoch_init {
            return true;
        }
        !self.eos_received
            && !self.draining
            && !self.has_mft_output
            && self.retry_packet.is_none()
            && self.first_free_slot().is_some()
            && self.budget != Some(0)
    }

    fn apply_stream_init(&mut self, init: StreamInit) -> Result<(), Exit> {
        if init.codec != self.codec || init.width != self.width || init.height != self.height {
            return Err(Fail::new(ErrorCode::UnsupportedFormat, "stream parameters changed").into());
        }
        let codec_config = CodecConfig::parse(init.codec, &init.codec_private)?;
        codec_config.validate_stream_dimensions(init.width, init.height)?;
        if let (Some(prev), Some(next)) = (self.codec_config.mpeg4_vol.as_ref(), codec_config.mpeg4_vol.as_ref())
            && !prev.same_stream_params(next)
        {
            return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol changed after seek").into());
        }
        if let Some(ref vol) = codec_config.mpeg4_vol {
            self.mft.set_mpeg4_vol(vol)?;
        }
        self.mft.reset_for_seek_fixed_pool(&self.gpu)?;
        self.codec_config = codec_config;
        self.awaiting_epoch_init = false;
        self.retry_packet = None;
        self.has_mft_output = false;
        self.draining = false;
        self.need_params = true;
        self.last_pts_us = None;
        self.hevc_filter.on_discontinuity();
        Ok(())
    }

    fn check_monotonic_pts(&mut self, pts_us: i64) -> Result<(), Fail> {
        if let Some(prev) = self.last_pts_us
            && pts_us < prev
        {
            return Err(Fail::new(ErrorCode::CorruptMedia, "pts inversion"));
        }
        self.last_pts_us = Some(pts_us);
        Ok(())
    }
}

enum NextAction {
    Control(ControlInput),
    PullOutput,
    EmitEos,
    RetryPacket,
    Packet(QueuedPacket),
    PacketErr(PacketError),
    PacketEof,
    PacketTimeout,
    FutureEpochTimeout,
}

struct Bridge<'a, W: Write, PI: Read + Send + 'static, PO: Write + Send + 'static> {
    config: BridgeConfig,
    control_out: &'a mut W,
    shared: Arc<(Mutex<BridgeShared>, Condvar)>,
    injected_packet_in: Option<PI>,
    packet_out: Option<PO>,
    handed_packet_out: Option<utsushi_process::DuplexPipeWriter>,
    active: Option<ActiveBridge>,
}

impl<W: Write, PI: Read + Send + 'static, PO: Write + Send + 'static> Bridge<'_, W, PI, PO> {
    fn send_control(&mut self, msg: &Message) -> Result<(), Exit> {
        write_message(self.control_out, msg).map(drop).map_err(|_| Exit::PrincipalGone)
    }

    fn send_packet_back(&mut self, msg: &PacketMessage) {
        if let Some(out) = self.handed_packet_out.as_mut() {
            let _ = write_packet_message(out, msg);
            let _ = out.flush();
        } else if let Some(out) = self.packet_out.as_mut() {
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
                NextAction::PullOutput => self.pull_and_emit_one_frame()?,
                NextAction::EmitEos => {
                    let epoch = self.active.as_ref().map(|a| a.epoch).unwrap_or(0);
                    if let Some(active) = self.active.as_mut() {
                        active.eos_sent = true;
                        active.budget = None;
                    }
                    self.send_control(&Message::Eos { epoch })?;
                }
                NextAction::RetryPacket => self.retry_pending_packet()?,
                NextAction::Packet(queued) => self.handle_packet(queued)?,
                NextAction::PacketErr(err) => {
                    if is_peer_channel_closed(&err) {
                        return Err(Exit::PrincipalGone);
                    }
                    let code = err.to_error_code();
                    self.send_packet_back(&PacketMessage::Error { code });
                    return Err(Fail::new(code, "packet read").into());
                }
                NextAction::PacketEof => {
                    // Fermeture prématurée du canal paquets sans Eos ni Cancel (pair mort / tube
                    // fermé par l'OS avant la fin de processus) : ne pas attribuer au média (CF2d.3-3).
                    let need_eos = self.active.as_ref().is_some_and(|a| !a.eos_received);
                    if need_eos {
                        return Err(Exit::PrincipalGone);
                    }
                }
                NextAction::PacketTimeout => {
                    self.send_packet_back(&PacketMessage::Error { code: ErrorCode::CorruptMedia });
                    return Err(Fail::new(ErrorCode::CorruptMedia, "packet channel idle timeout").into());
                }
                NextAction::FutureEpochTimeout => {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "future stream init without seek").into());
                }
            }
        }
    }

    fn open_session(&mut self, epoch: u32, file_handle: u64, start_us: i64) -> Result<(), Exit> {
        if let Some(packet_in) = self.injected_packet_in.take() {
            spawn_packet_reader(packet_in, Arc::clone(&self.shared));
        } else {
            let (pkt_in, pkt_out) = utsushi_process::child_side::take_handed_pipe_duplex(file_handle)
                .map_err(|_| Fail::new(ErrorCode::OpenFailed, "pipe handle refused"))?;
            spawn_packet_reader(pkt_in, Arc::clone(&self.shared));
            self.handed_packet_out = Some(pkt_out);
        }

        let gpu = Gpu::new(self.config.luid)?;
        self.send_packet_back(&PacketMessage::Hello { role: Role::Decode });

        let mut packet_session = PacketSession::new();
        // Attend Hello(Analyze) puis StreamInit(epoch) sur le canal v1 tout en surveillant le contrôle v3.
        let mut init_idle_since = Instant::now();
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
                    if let Some(queued) = st.packet_queue.pop_front() {
                        if is_counted_packet(&queued.msg) {
                            st.queued_items = st.queued_items.saturating_sub(1);
                            st.queued_bytes = st.queued_bytes.saturating_sub(queued.bytes);
                        }
                        break NextAction::Packet(queued);
                    }
                    if st.packet_eof {
                        break NextAction::PacketEof;
                    }
                    let elapsed = init_idle_since.elapsed();
                    if elapsed >= PACKET_INIT_IDLE_TIMEOUT {
                        break NextAction::PacketTimeout;
                    }
                    let remaining = PACKET_INIT_IDLE_TIMEOUT.saturating_sub(elapsed);
                    let (guard, _) = self.shared.1.wait_timeout(st, remaining).unwrap_or_else(|e| e.into_inner());
                    st = guard;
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
                    if is_peer_channel_closed(&err) {
                        return Err(Exit::PrincipalGone);
                    }
                    let code = err.to_error_code();
                    self.send_packet_back(&PacketMessage::Error { code });
                    return Err(Fail::new(code, "packet init read").into());
                }
                NextAction::PacketEof => {
                    // Fermeture prématurée du canal paquets avant StreamInit : pair parti, pas CorruptMedia.
                    return Err(Exit::PrincipalGone);
                }
                NextAction::PacketTimeout => {
                    self.send_packet_back(&PacketMessage::Error { code: ErrorCode::CorruptMedia });
                    return Err(Fail::new(ErrorCode::CorruptMedia, "packet channel idle before init").into());
                }
                NextAction::Packet(queued) => {
                    init_idle_since = Instant::now();
                    let (msg, bytes) = (queued.msg, queued.bytes);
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
                NextAction::PullOutput
                | NextAction::EmitEos
                | NextAction::RetryPacket
                | NextAction::FutureEpochTimeout => unreachable!(),
            }
        };

        let codec_config = CodecConfig::parse(init.codec, &init.codec_private)?;
        codec_config.validate_stream_dimensions(init.width, init.height)?;
        let mut mft = MftDecoder::open_with_store_dir_and_format(
            &gpu,
            init.codec,
            init.width,
            init.height,
            self.config.hevc_store_dir.as_deref(),
            codec_config.pixel_format,
        )?;
        if let Some(ref vol) = codec_config.mpeg4_vol {
            mft.set_mpeg4_vol(vol)?;
        }
        let pool_init = PoolInit {
            epoch,
            luid: gpu.luid(),
            width: mft.pool().width,
            height: mft.pool().height,
            matrix: init.matrix,
            full_range: init.full_range,
            pixel_format: mft.pixel_format(),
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
            slot_fences: [None; POOL_SLOTS],
            fence_value: 0,
            budget: None,
            awaiting_epoch_init: false,
            deferred_init: None,
            packet_wait_since: None,
            retry_packet: None,
            has_mft_output: false,
            draining: false,
            eos_received: false,
            eos_sent: false,
            need_params: true,
            last_pts_us: None,
        });
        Ok(())
    }

    fn next_action(&mut self) -> NextAction {
        let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(ctrl) = st.control_queue.pop_front() {
                return NextAction::Control(ctrl);
            }
            if let Some(err) = st.packet_err.take() {
                return NextAction::PacketErr(err);
            }

            let mut future_since: Option<Instant> = None;
            let mut idle_wait: Option<(Instant, Duration)> = None;

            if let Some(active) = self.active.as_mut() {
                // Démarre le délai d'époque future dès l'arrivée du message en file, quel que soit
                // l'état du pool (slots retenus, pause Step, après EOS ou `deferred_init`).
                let earliest_future = active
                    .deferred_init
                    .as_ref()
                    .map(|d| d.received_at)
                    .into_iter()
                    .chain(
                        st.packet_queue
                            .iter()
                            .filter(|q| packet_message_epoch(&q.msg).is_some_and(|ep| ep > active.epoch))
                            .map(|q| q.received_at),
                    )
                    .min();
                if let Some(since) = earliest_future {
                    if since.elapsed() >= FUTURE_EPOCH_TIMEOUT {
                        return NextAction::FutureEpochTimeout;
                    }
                    future_since = Some(since);
                }

                if active.can_pull_output() {
                    active.packet_wait_since = None;
                    return NextAction::PullOutput;
                }
                if active.can_emit_eos() {
                    active.packet_wait_since = None;
                    return NextAction::EmitEos;
                }
                if active.can_retry_packet() {
                    active.packet_wait_since = None;
                    return NextAction::RetryPacket;
                }
                if active.can_pull_packet() {
                    if let Some(queued) = st.packet_queue.pop_front() {
                        active.packet_wait_since = None;
                        // Un StreamInit d'époque future reste retenu dans `deferred_init` : on garde
                        // son comptage dans la borne de file (64 trames / 32 Mio) jusqu'au `Seek`.
                        let defer = matches!(&queued.msg, PacketMessage::StreamInit(init) if init.epoch > active.epoch);
                        if !defer && is_counted_packet(&queued.msg) {
                            st.queued_items = st.queued_items.saturating_sub(1);
                            st.queued_bytes = st.queued_bytes.saturating_sub(queued.bytes);
                        }
                        return NextAction::Packet(queued);
                    }
                    if st.packet_eof {
                        active.packet_wait_since = None;
                        return NextAction::PacketEof;
                    }
                    let since = *active.packet_wait_since.get_or_insert_with(Instant::now);
                    let limit = if active.awaiting_epoch_init { PACKET_INIT_IDLE_TIMEOUT } else { PACKET_IDLE_TIMEOUT };
                    if since.elapsed() >= limit {
                        return NextAction::PacketTimeout;
                    }
                    idle_wait = Some((since, limit));
                } else {
                    active.packet_wait_since = None;
                }
            }

            let wait_for = [
                future_since.map(|s| FUTURE_EPOCH_TIMEOUT.saturating_sub(s.elapsed())),
                idle_wait.map(|(s, limit)| limit.saturating_sub(s.elapsed())),
            ]
            .into_iter()
            .flatten()
            .min();

            if let Some(remaining) = wait_for {
                if remaining.is_zero() {
                    continue;
                }
                let (guard, _) = self.shared.1.wait_timeout(st, remaining).unwrap_or_else(|e| e.into_inner());
                st = guard;
            } else {
                st = self.shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    fn handle_control(&mut self, msg: Message) -> Result<(), Exit> {
        match msg {
            Message::Open { .. } => Err(Fail::new(ErrorCode::Internal, "open after the first open").into()),
            Message::Rate { .. } => Err(Fail::new(ErrorCode::NotSupported, "reserved message").into()),
            Message::Seek { epoch, mode, target_us } => {
                let released_deferred_bytes = {
                    let Some(active) = self.active.as_mut() else {
                        return Err(Fail::new(ErrorCode::Internal, "seek before open").into());
                    };
                    if epoch <= active.epoch {
                        return Err(Fail::new(ErrorCode::Internal, "seek epoch does not increase").into());
                    }
                    active.retry_packet = None;
                    active.has_mft_output = false;
                    active.draining = false;
                    active.slot_fences = [None; POOL_SLOTS];
                    active.epoch = epoch;
                    active.discard_before_us = discard_threshold(mode, target_us);
                    active.budget = None;
                    active.packet_wait_since = None;
                    active.eos_received = false;
                    active.eos_sent = false;
                    active.need_params = true;
                    active.last_pts_us = None;
                    active.hevc_filter.on_discontinuity();

                    match active.deferred_init.as_ref().map(|d| d.init.epoch) {
                        Some(dep) if dep == epoch => {
                            let deferred = active.deferred_init.take().unwrap();
                            active.apply_stream_init(deferred.init)?;
                            Some(deferred.bytes)
                        }
                        Some(dep) if dep < epoch => {
                            let deferred = active.deferred_init.take().unwrap();
                            active.awaiting_epoch_init = true;
                            Some(deferred.bytes)
                        }
                        _ => {
                            active.awaiting_epoch_init = true;
                            None
                        }
                    }
                };
                let (free_items, free_bytes) = {
                    let mut st = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.seek_window(epoch, released_deferred_bytes)
                };
                // Ouvre la fenêtre de crédits de la nouvelle époque pour le producteur réel
                // (`demux_stream` remet son crédit à 0 sur `Seek`, sans dépasser la capacité libre).
                if free_items > 0 && free_bytes > 0 {
                    self.send_packet_back(&PacketMessage::Credit {
                        epoch,
                        packets: free_items as u32,
                        bytes: free_bytes as u32,
                    });
                }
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
                self.send_control(&Message::StatsReply { epoch, video_bitrate_bps: 0, audio_bitrate_bps: 0 })
            }
            Message::FrameRelease { epoch, slot, fence_val } => {
                let Some(active) = self.active.as_mut() else {
                    return Err(Fail::new(ErrorCode::Internal, "frame release before open").into());
                };
                if epoch > active.epoch {
                    return Err(Fail::new(ErrorCode::Internal, "frame release future epoch").into());
                }
                if epoch == active.epoch {
                    let held = active
                        .slot_fences
                        .get_mut(slot as usize)
                        .ok_or_else(|| Fail::new(ErrorCode::Internal, "release outside the pool"))?;
                    match *held {
                        Some(expected) if expected == fence_val => *held = None,
                        Some(_) => {
                            return Err(Fail::new(ErrorCode::Internal, "frame release fence mismatch").into());
                        }
                        None => return Err(Fail::new(ErrorCode::Internal, "frame release slot not held").into()),
                    }
                }
                Ok(())
            }
            _ => Err(Fail::new(ErrorCode::Internal, "unexpected message").into()),
        }
    }

    fn pull_and_emit_one_frame(&mut self) -> Result<(), Exit> {
        let message = {
            let Some(active) = self.active.as_mut() else {
                return Ok(());
            };
            let Some(frame) = active.mft.pull_one_output_raw(&active.gpu, false)? else {
                active.has_mft_output = false;
                if active.draining {
                    active.draining = false;
                    active.eos_received = true;
                }
                return Ok(());
            };
            active.check_monotonic_pts(frame.pts_us)?;
            if frame.pts_us < active.discard_before_us {
                // `frame` (et son `IMFSample`) est libéré immédiatement.
                return Ok(());
            }
            let slot = active.first_free_slot().ok_or_else(|| Fail::new(ErrorCode::Internal, "no free slot"))?;
            active.fence_value = active.fence_value.saturating_add(1);
            let fence_val = active.fence_value;
            active.mft.copy_raw_frame(&active.gpu, &frame, slot, fence_val)?;
            let pts_us = frame.pts_us;
            // Libère `frame` (et son `IMFSample`) dès la copie GPU soumise, avant tout autre appel MFT.
            drop(frame);
            active.slot_fences[slot] = Some(fence_val);
            if let Some(remaining) = active.budget.as_mut() {
                *remaining = remaining.saturating_sub(1);
            }
            Message::FrameReady { epoch: active.epoch, slot: slot as u32, fence_val, pts_us }
        };
        self.send_control(&message)
    }

    fn retry_pending_packet(&mut self) -> Result<(), Exit> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let Some((annexb, pts_us)) = active.retry_packet.take() else {
            return Ok(());
        };
        if active.mft.try_push_input(&annexb, pts_us)? {
            active.has_mft_output = true;
            Ok(())
        } else {
            Err(Fail::new(ErrorCode::DecoderFailed, "mft not accepting without output").into())
        }
    }

    fn handle_packet(&mut self, queued: QueuedPacket) -> Result<(), Exit> {
        let QueuedPacket { msg, bytes, received_at } = queued;
        let mut credit_epoch = match &msg {
            PacketMessage::VideoPacket(p) => Some(p.epoch),
            _ => None,
        };

        let result = {
            let Some(active) = self.active.as_mut() else {
                return Err(Fail::new(ErrorCode::Internal, "packet without active session").into());
            };

            active.packet_session.receive(&msg).map_err(|e| Fail::new(e.to_error_code(), "packet session"))?;

            match msg {
                PacketMessage::StreamInit(init) => {
                    if init.epoch < active.epoch {
                        // Déjà écarté à la lecture et au `Seek` (`min_epoch`) : jamais de crédit pour une place
                        // que la fenêtre du `Seek` a déjà rendue.
                        Ok(())
                    } else if init.epoch > active.epoch {
                        // Les deux tubes OS sont indépendants : on met en attente bornée (1 époque max,
                        // comptée dans la file <= 64 trames / <= 32 Mio, délai FUTURE_EPOCH_TIMEOUT dès l'arrivée).
                        active.deferred_init = Some(DeferredStreamInit { init, bytes, received_at });
                        Ok(())
                    } else {
                        credit_epoch = Some(init.epoch);
                        active.apply_stream_init(init)
                    }
                }
                PacketMessage::VideoPacket(pkt) => {
                    if pkt.epoch < active.epoch {
                        credit_epoch = None;
                        Ok(())
                    } else if active.awaiting_epoch_init {
                        Ok(())
                    } else if pkt.epoch > active.epoch {
                        Err(Fail::new(ErrorCode::CorruptMedia, "packet future epoch").into())
                    } else {
                        if pkt.discontinuity {
                            active.hevc_filter.on_discontinuity();
                        }
                        let prepend = active.need_params || pkt.is_keyframe || pkt.discontinuity;
                        let Some(annexb) =
                            active.hevc_filter.filter_packet_to_annexb(&active.codec_config, &pkt.data, prepend)?
                        else {
                            return Ok(());
                        };
                        if active.mft.try_push_input(&annexb, pkt.pts_us)? {
                            active.need_params = false;
                            active.has_mft_output = true;
                        } else {
                            active.retry_packet = Some((annexb, pkt.pts_us));
                            active.has_mft_output = true;
                        }
                        Ok(())
                    }
                }
                PacketMessage::Eos { epoch } => {
                    if epoch < active.epoch || active.awaiting_epoch_init {
                        Ok(())
                    } else if epoch > active.epoch {
                        Err(Fail::new(ErrorCode::CorruptMedia, "eos future epoch").into())
                    } else {
                        active.mft.begin_drain()?;
                        active.draining = true;
                        active.has_mft_output = true;
                        Ok(())
                    }
                }
                PacketMessage::Cancel { .. } => {
                    active.retry_packet = None;
                    active.has_mft_output = false;
                    active.draining = false;
                    Err(Exit::PrincipalGone)
                }
                PacketMessage::Error { code } => Err(Fail::new(code, "packet peer error").into()),
                PacketMessage::Hello { .. } | PacketMessage::Credit { .. } => {
                    Err(Fail::new(ErrorCode::CorruptMedia, "unexpected packet message").into())
                }
            }
        };

        if let Some(ep) = credit_epoch
            && bytes > 0
        {
            self.send_packet_back(&PacketMessage::Credit { epoch: ep, packets: 1, bytes: bytes as u32 });
        }
        result
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use utsushi_ipc::packet::VideoPacket;

    fn video(epoch: u32, len: usize) -> PacketMessage {
        PacketMessage::VideoPacket(VideoPacket {
            epoch,
            pts_us: 0,
            dts_us: None,
            is_keyframe: false,
            discontinuity: false,
            data: vec![0x65; len],
        })
    }

    fn init(epoch: u32) -> PacketMessage {
        PacketMessage::StreamInit(StreamInit {
            epoch,
            codec: Codec::H264,
            width: 64,
            height: 64,
            matrix: utsushi_ipc::ColorMatrix::Bt709,
            full_range: false,
            sar: None,
            rotation: utsushi_ipc::Rotation::Deg0,
            codec_private: vec![1, 2, 3],
        })
    }

    fn admit(shared: &mut BridgeShared, msg: PacketMessage) -> Result<(), PacketError> {
        let bytes = msg.queued_bytes();
        shared.admit(msg, bytes)
    }

    /// Dépile tout ce qui est en file vers la session, comme la boucle principale.
    fn deliver_all(shared: &mut BridgeShared, session: &mut PacketSession) -> usize {
        let mut delivered = 0;
        while let Some(queued) = shared.packet_queue.pop_front() {
            if is_counted_packet(&queued.msg) {
                shared.queued_items -= 1;
                shared.queued_bytes -= queued.bytes;
            }
            session.receive(&queued.msg).expect("la session accepte tout ce qui lui parvient");
            delivered += 1;
        }
        delivered
    }

    /// GIVEN une file pleine de 64 petits paquets de l'époque 1 (moins de 100 Kio au total, donc moins que l'image
    /// clé d'un film 1080p) WHEN le `Seek` de l'époque 2 est pris THEN la fenêtre ouverte au producteur est toute
    /// la capacité de la file, et non celle des seuls octets des paquets abandonnés.
    #[test]
    fn given_a_full_queue_of_stale_packets_when_a_seek_is_handled_then_the_whole_window_is_opened() {
        let mut shared = BridgeShared::new();
        for _ in 0..MAX_PACKET_QUEUE_ITEMS {
            admit(&mut shared, video(1, 1_500)).unwrap();
        }
        assert_eq!(shared.queued_items, MAX_PACKET_QUEUE_ITEMS);
        assert!(shared.queued_bytes < 100 * 1024);

        let window = shared.seek_window(2, None);

        assert_eq!(window, (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES));
        assert!(shared.packet_queue.is_empty());
        assert_eq!((shared.queued_items, shared.queued_bytes), (0, 0));
    }

    /// GIVEN des paquets des époques 1 et 2 en file WHEN le `Seek` de l'époque 2 est pris THEN seuls ceux de
    /// l'époque 1 sont écartés, les autres restent comptés et la fenêtre exclut leur place.
    #[test]
    fn given_packets_of_both_epochs_when_a_seek_is_handled_then_only_the_stale_ones_are_dropped() {
        let mut shared = BridgeShared::new();
        for msg in [video(1, 1_000), video(1, 2_000), init(2), video(2, 4_000)] {
            admit(&mut shared, msg).unwrap();
        }

        let window = shared.seek_window(2, None);

        assert_eq!(shared.packet_queue.len(), 2);
        assert_eq!((shared.queued_items, shared.queued_bytes), (2, 3 + 4_000));
        assert_eq!(window, (MAX_PACKET_QUEUE_ITEMS - 2, MAX_PACKET_QUEUE_BYTES - 4_003));
    }

    /// GIVEN un `StreamInit` différé libéré par le `Seek` WHEN la fenêtre est calculée THEN sa place n'est rendue
    /// qu'une fois, sans jamais dépasser la capacité de la file (et plus aucun crédit à part pour lui).
    #[test]
    fn given_a_released_deferred_init_when_a_seek_is_handled_then_its_slot_is_returned_once() {
        let mut shared = BridgeShared::new();
        shared.queued_items = 1;
        shared.queued_bytes = 300;

        assert_eq!(shared.seek_window(2, Some(300)), (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES));
        assert_eq!(shared.seek_window(3, Some(300)), (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES));
    }

    /// GIVEN `StreamInit(2)` en file puis écarté par le `Seek(3)` WHEN `VideoPacket(2)` et `Eos(2)` arrivent encore
    /// du tube THEN ils sont écartés à la lecture et la session de paquets ne voit jamais d'époque 2 sans son
    /// `StreamInit` : `StreamInit(3)` puis `VideoPacket(3)` passent sans `EpochMismatch`.
    #[test]
    fn given_a_purged_stream_init_when_its_packets_still_come_then_the_session_never_sees_them() {
        let mut shared = BridgeShared::new();
        let mut session = PacketSession::new();
        session.receive(&PacketMessage::Hello { role: Role::Analyze }).unwrap();
        admit(&mut shared, init(1)).unwrap();
        assert_eq!(deliver_all(&mut shared, &mut session), 1);
        admit(&mut shared, init(2)).unwrap();
        shared.seek_window(3, None);

        admit(&mut shared, video(2, 500)).expect("écarté, pas refusé");
        admit(&mut shared, PacketMessage::Eos { epoch: 2 }).expect("écarté, pas refusé");
        assert!(shared.packet_queue.is_empty());
        admit(&mut shared, init(3)).unwrap();
        admit(&mut shared, video(3, 500)).unwrap();

        assert_eq!(deliver_all(&mut shared, &mut session), 2);
        assert_eq!(session.epoch(), Some(3));
    }

    /// GIVEN des paquets périmés encore dans le tube WHEN ils sont lus après le `Seek` THEN ils n'occupent aucune
    /// place et ne rendent aucun crédit : toute la fenêtre reste pour la nouvelle époque, sans débordement, y
    /// compris avec un `StreamInit` différé libéré.
    #[test]
    fn given_stale_packets_in_the_pipe_when_they_are_read_then_they_take_no_slot() {
        let mut shared = BridgeShared::new();
        let window = shared.seek_window(2, Some(300));
        assert_eq!(window, (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES));

        for _ in 0..MAX_PACKET_QUEUE_ITEMS {
            admit(&mut shared, video(1, 1_000)).unwrap();
        }
        assert_eq!((shared.queued_items, shared.queued_bytes), (0, 0));
        assert!(shared.packet_queue.is_empty());
        for _ in 0..MAX_PACKET_QUEUE_ITEMS {
            admit(&mut shared, video(2, 1_000)).unwrap();
        }
        assert_eq!(shared.queued_items, MAX_PACKET_QUEUE_ITEMS);
    }

    /// GIVEN la borne en octets WHEN de gros paquets de la nouvelle époque remplissent la fenêtre THEN les octets
    /// comptés atteignent exactement la capacité, sans la dépasser, après un `Seek` qui a écarté de gros paquets.
    #[test]
    fn given_big_packets_when_a_seek_is_handled_then_the_byte_window_is_exact() {
        let mut shared = BridgeShared::new();
        let big = 4 * 1024 * 1024;
        for _ in 0..4 {
            admit(&mut shared, video(1, big)).unwrap();
        }
        let window = shared.seek_window(2, None);
        assert_eq!(window, (MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES));
        for _ in 0..(MAX_PACKET_QUEUE_BYTES / big) {
            admit(&mut shared, video(2, big)).unwrap();
        }
        assert_eq!(shared.queued_bytes, MAX_PACKET_QUEUE_BYTES);
    }

    /// GIVEN un producteur hostile WHEN il envoie après un `Seek` plus de messages périmés que la capacité de la
    /// file (ce que son crédit d'avant le `Seek` ne permettait pas), en nombre ou en octets, THEN il est refusé
    /// aussitôt (`QueueLimitExceeded`), sans attente, et rien n'entre en file.
    #[test]
    fn given_a_hostile_producer_when_it_floods_stale_packets_then_it_is_refused_at_once() {
        let mut shared = BridgeShared::new();
        shared.seek_window(2, None);
        for _ in 0..MAX_PACKET_QUEUE_ITEMS {
            admit(&mut shared, video(1, 10)).unwrap();
        }
        let started = Instant::now();
        let refused = admit(&mut shared, video(1, 10));
        assert!(matches!(refused, Err(PacketError::QueueLimitExceeded { .. })), "{refused:?}");
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(shared.packet_queue.is_empty());

        let mut shared = BridgeShared::new();
        shared.seek_window(2, None);
        let big = 16 * 1024 * 1024;
        admit(&mut shared, video(1, big)).unwrap();
        admit(&mut shared, video(1, big)).unwrap();
        assert!(matches!(admit(&mut shared, video(1, 1)), Err(PacketError::QueueLimitExceeded { .. })));
    }

    /// GIVEN un `Seek` vers l'epoque N=2 WHEN un producteur compromis envoie `StreamInit(H264, 2)`
    /// puis un `StreamInit(Mpeg4Part2, 1)` perime, suivi d'un `VideoPacket` H.264 sans prefixes NALU
    /// valides THEN le `StreamInit` perime ne doit pas ecraser `nal_length_size` a `Some(0)` et le
    /// paquet H.264 malforme doit etre rejete avec `PacketError::InvalidNalu`.
    #[test]
    fn given_stale_mpeg4_stream_init_after_h264_when_invalid_h264_packet_follows_then_rejected_as_invalid_nalu() {
        use std::io::Cursor;
        use utsushi_ipc::{ColorMatrix, Rotation, Sar};

        let mut wire = Vec::new();
        write_packet_message(&mut wire, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        // avcC minimal valide avec lengthSizeMinusOne = 3 -> nal_length_size = 4.
        let avcc = vec![0x01, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x28];
        write_packet_message(
            &mut wire,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 2,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: avcc,
            }),
        )
        .unwrap();
        // StreamInit Mpeg4Part2 d'epoque perimee (1 < min_epoch = 2).
        write_packet_message(
            &mut wire,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Mpeg4Part2,
                width: 512,
                height: 272,
                matrix: ColorMatrix::Bt601,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: vec![0x00, 0x00, 0x01, 0x20, 0x00],
            }),
        )
        .unwrap();
        // Paquet H.264 avec prefixe NALU 4 octets invalide (0x7FFFFFFF depasse la taille du paquet).
        write_packet_message(
            &mut wire,
            &PacketMessage::VideoPacket(utsushi_ipc::packet::VideoPacket {
                epoch: 2,
                pts_us: 33_333,
                dts_us: None,
                is_keyframe: true,
                discontinuity: false,
                data: vec![0x7F, 0xFF, 0xFF, 0xFF, 0x65],
            }),
        )
        .unwrap();

        let shared = Arc::new((Mutex::new(BridgeShared::new()), Condvar::new()));
        shared.0.lock().unwrap().seek_window(2, None);
        spawn_packet_reader(Cursor::new(wire), Arc::clone(&shared));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut st = shared.0.lock().unwrap();
        while st.packet_err.is_none() && !st.packet_eof && Instant::now() < deadline {
            let (guard, _) = shared.1.wait_timeout(st, Duration::from_millis(50)).unwrap();
            st = guard;
        }
        assert_eq!(st.packet_err, Some(PacketError::EpochNotIncreasing { current: 2, got: 1 }));
    }

    /// Variante sans `seek_window(2, None)` (avant que le pont traite `Seek(2)`) :
    /// `StreamInit(H264, 2)` puis `StreamInit(Mpeg4Part2, 1)` doit etre rejete immediatement avec
    /// `PacketError::EpochNotIncreasing { current: 2, got: 1 }`, sans ecraser `nal_length_size`.
    #[test]
    fn given_decreasing_stream_init_epoch_before_seek_when_read_then_rejected_as_epoch_not_increasing() {
        use std::io::Cursor;
        use utsushi_ipc::{ColorMatrix, Rotation, Sar};

        let mut wire = Vec::new();
        write_packet_message(&mut wire, &PacketMessage::Hello { role: Role::Analyze }).unwrap();
        let avcc = vec![0x01, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x28];
        write_packet_message(
            &mut wire,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 2,
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: avcc,
            }),
        )
        .unwrap();
        write_packet_message(
            &mut wire,
            &PacketMessage::StreamInit(StreamInit {
                epoch: 1,
                codec: Codec::Mpeg4Part2,
                width: 512,
                height: 272,
                matrix: ColorMatrix::Bt601,
                full_range: false,
                sar: Sar::new(1, 1),
                rotation: Rotation::Deg0,
                codec_private: vec![0x00, 0x00, 0x01, 0x20, 0x00],
            }),
        )
        .unwrap();
        write_packet_message(
            &mut wire,
            &PacketMessage::VideoPacket(utsushi_ipc::packet::VideoPacket {
                epoch: 2,
                pts_us: 33_333,
                dts_us: None,
                is_keyframe: true,
                discontinuity: false,
                data: vec![0x7F, 0xFF, 0xFF, 0xFF, 0x65],
            }),
        )
        .unwrap();

        let shared = Arc::new((Mutex::new(BridgeShared::new()), Condvar::new()));
        // Pas de `seek_window(2, None)` : simule l'arrivee avant traitement de Seek(2).
        spawn_packet_reader(Cursor::new(wire), Arc::clone(&shared));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut st = shared.0.lock().unwrap();
        while st.packet_err.is_none() && !st.packet_eof && Instant::now() < deadline {
            let (guard, _) = shared.1.wait_timeout(st, Duration::from_millis(50)).unwrap();
            st = guard;
        }
        assert_eq!(st.packet_err, Some(PacketError::EpochNotIncreasing { current: 2, got: 1 }));
    }
}
