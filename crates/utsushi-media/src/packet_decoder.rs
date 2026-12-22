//! Consommateur du canal de paquets v1 côté `utsushi-decode` (sous-lot F.2a).
//!
//! Relie `utsushi_ipc::packet` (revalidation de session et bornes) à l'adaptateur Annex B ([`crate::annexb`])
//! et au décodeur MFT D3D11 ([`crate::mft`]). Zéro `unsafe`.

use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use utsushi_ipc::ErrorCode;
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, MAX_VIDEO_PACKET_LEN, PacketError, PacketMessage, PacketSession,
    nal_length_size_from_codec_private, read_packet_message_with_scratch_budget,
};

use crate::annexb::{CodecConfig, HevcOpenGopFilter};
use crate::error::Fail;
use crate::gpu::Gpu;
use crate::mft::{DecodedFrame, MftDecoder};

/// Session de décodage GPU alimentée par des messages du canal de paquets v1.
pub struct PacketDecoder<'a> {
    gpu: &'a Gpu,
    session: PacketSession,
    config: Option<CodecConfig>,
    mft: Option<MftDecoder>,
    need_params: bool,
    last_pts_us: Option<i64>,
    hevc_filter: HevcOpenGopFilter,
    hevc_store_dir: Option<PathBuf>,
}

impl<'a> PacketDecoder<'a> {
    pub fn new(gpu: &'a Gpu) -> PacketDecoder<'a> {
        Self::new_with_store_dir(gpu, None)
    }

    pub fn new_with_store_dir(gpu: &'a Gpu, hevc_store_dir: Option<&Path>) -> PacketDecoder<'a> {
        PacketDecoder {
            gpu,
            session: PacketSession::new(),
            config: None,
            mft: None,
            need_params: true,
            last_pts_us: None,
            hevc_filter: HevcOpenGopFilter::new(),
            hevc_store_dir: hevc_store_dir.map(Path::to_path_buf),
        }
    }

    pub fn mft(&self) -> Option<&MftDecoder> {
        self.mft.as_ref()
    }

    /// Revalide `msg` via l'automate v1 puis l'exécute (configuration, décodage GPU, drain ou fermeture).
    pub fn handle_message(&mut self, msg: &PacketMessage) -> Result<Vec<DecodedFrame>, Fail> {
        self.session.receive(msg).map_err(|e| Fail::new(e.to_error_code(), "packet session"))?;

        match msg {
            PacketMessage::Hello { .. } => Ok(Vec::new()),
            PacketMessage::StreamInit(init) => {
                let config = CodecConfig::parse(init.codec, &init.codec_private)?;
                config.validate_stream_dimensions(init.width, init.height)?;
                if let (Some(prev), Some(next)) =
                    (self.config.as_ref().and_then(|c| c.mpeg4_vol.as_ref()), config.mpeg4_vol.as_ref())
                    && !prev.same_stream_params(next)
                {
                    return Err(Fail::new(ErrorCode::UnsupportedProfile, "mpeg4 vol changed on stream init"));
                }
                match self.mft.as_mut() {
                    Some(mft)
                        if mft.codec() == init.codec && mft.width() == init.width && mft.height() == init.height =>
                    {
                        if let Some(ref vol) = config.mpeg4_vol {
                            mft.set_mpeg4_vol(vol)?;
                        }
                        mft.reset_for_seek(self.gpu)?;
                    }
                    _ => {
                        self.mft = None;
                        let mut mft = MftDecoder::open_with_store_dir(
                            self.gpu,
                            init.codec,
                            init.width,
                            init.height,
                            self.hevc_store_dir.as_deref(),
                        )?;
                        if let Some(ref vol) = config.mpeg4_vol {
                            mft.set_mpeg4_vol(vol)?;
                        }
                        self.mft = Some(mft);
                    }
                }
                self.config = Some(config);
                self.need_params = true;
                self.last_pts_us = None;
                self.hevc_filter.on_discontinuity();
                Ok(Vec::new())
            }
            PacketMessage::VideoPacket(pkt) => {
                let config = self.config.as_ref().ok_or_else(|| Fail::new(ErrorCode::Internal, "missing config"))?;
                if pkt.discontinuity {
                    self.hevc_filter.on_discontinuity();
                }
                let prepend = self.need_params || pkt.is_keyframe || pkt.discontinuity;
                let Some(annexb) = self.hevc_filter.filter_packet_to_annexb(config, &pkt.data, prepend)? else {
                    return Ok(Vec::new());
                };
                let mft = self.mft.as_mut().ok_or_else(|| Fail::new(ErrorCode::Internal, "missing mft"))?;
                let frames = mft.push_packet(self.gpu, &annexb, pkt.pts_us)?;
                self.need_params = false;
                self.check_monotonic_pts(&frames)?;
                Ok(frames)
            }
            PacketMessage::Eos { .. } => {
                let mft = self.mft.as_mut().ok_or_else(|| Fail::new(ErrorCode::Internal, "missing mft"))?;
                let frames = mft.drain(self.gpu)?;
                self.check_monotonic_pts(&frames)?;
                Ok(frames)
            }
            PacketMessage::Cancel { .. } => {
                self.mft = None;
                self.config = None;
                self.last_pts_us = None;
                Ok(Vec::new())
            }
            PacketMessage::Error { code } => {
                self.mft = None;
                self.config = None;
                Err(Fail::new(*code, "packet peer error"))
            }
            PacketMessage::Credit { .. } => Err(Fail::new(ErrorCode::CorruptMedia, "unexpected credit")),
        }
    }

    fn check_monotonic_pts(&mut self, frames: &[DecodedFrame]) -> Result<(), Fail> {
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

fn message_queue_bytes(msg: &PacketMessage) -> usize {
    match msg {
        PacketMessage::StreamInit(init) => init.codec_private.len(),
        PacketMessage::VideoPacket(pkt) => pkt.data.len(),
        _ => 0,
    }
}

struct ChannelQueueState {
    queue: VecDeque<PacketMessage>,
    queued_items: usize,
    queued_bytes: usize,
    read_err: Option<PacketError>,
    eof: bool,
    stopped: bool,
}

#[cfg(all(feature = "test-hooks", not(debug_assertions)))]
compile_error!("la feature `test-hooks` est réservée aux tests debug et interdite dans un binaire release");

/// Boucle processus fils du canal de paquets v1 (`utsushi-decode --luid <hex> --packet-channel`).
///
/// Un thread lecteur alimente une file bornée (`MAX_PACKET_QUEUE_ITEMS` = 64 trames,
/// `MAX_PACKET_QUEUE_BYTES` = 32 Mio) via `read_packet_message_with_scratch_budget` (tampon fixe
/// pré-alloué à `MAX_VIDEO_PACKET_LEN`, budgets persistants entre lectures, revalidation complète
/// avant allocation). Le thread principal décode sur GPU D3D11 sans retour CPU (D2) et écrit sur
/// `output` une ligne par image décodée (`FRAME <pts_us>`), crédit libéré (`CREDIT 1 <bytes>`),
/// fin de flux (`EOS`) ou faute typée (`ERR <code>`).
pub fn run_packet_channel(luid: u64, input: impl Read + Send + 'static, output: &mut impl Write) -> Result<(), Fail> {
    run_packet_channel_with_store_dir(luid, None, input, output)
}

/// Variante de [`run_packet_channel`] acceptant le dossier d'installation de l'extension Store HEVC
/// pré-vérifié par le principal hors AppContainer.
pub fn run_packet_channel_with_store_dir(
    luid: u64,
    hevc_store_dir: Option<&Path>,
    input: impl Read + Send + 'static,
    output: &mut impl Write,
) -> Result<(), Fail> {
    #[cfg(feature = "test-hooks")]
    {
        run_packet_channel_core(luid, hevc_store_dir, input, output, None, None)
    }
    #[cfg(not(feature = "test-hooks"))]
    {
        run_packet_channel_core(luid, hevc_store_dir, input, output)
    }
}

/// Variante de test de [`run_packet_channel`] exposant deux crochets de synchronisation :
/// - `on_before_decode` juste avant chaque appel à `PacketDecoder::handle_message` ;
/// - `on_reader_error` juste après publication de `read_err` par le lecteur (verrou relâché).
///
/// Réservée aux tests debug via la feature `test-hooks` (interdite en release par `compile_error!`).
#[cfg(feature = "test-hooks")]
pub fn run_packet_channel_with_hooks(
    luid: u64,
    input: impl Read + Send + 'static,
    output: &mut impl Write,
    mut on_before_decode: impl FnMut(&PacketMessage),
    on_reader_error: impl Fn(&PacketError) + Send + 'static,
) -> Result<(), Fail> {
    run_packet_channel_core(luid, None, input, output, Some(&mut on_before_decode), Some(Box::new(on_reader_error)))
}

#[cfg(feature = "test-hooks")]
type BeforeDecodeHook<'a> = &'a mut dyn FnMut(&PacketMessage);
#[cfg(feature = "test-hooks")]
type ReaderErrorHook = Box<dyn Fn(&PacketError) + Send>;

fn run_packet_channel_core(
    luid: u64,
    hevc_store_dir: Option<&Path>,
    input: impl Read + Send + 'static,
    output: &mut impl Write,
    #[cfg(feature = "test-hooks")] mut on_before_decode: Option<BeforeDecodeHook<'_>>,
    #[cfg(feature = "test-hooks")] on_reader_error: Option<ReaderErrorHook>,
) -> Result<(), Fail> {
    let gpu = Gpu::new(luid)?;
    let mut decoder = PacketDecoder::new_with_store_dir(&gpu, hevc_store_dir);
    let shared = Arc::new((
        Mutex::new(ChannelQueueState {
            queue: VecDeque::with_capacity(MAX_PACKET_QUEUE_ITEMS),
            queued_items: 0,
            queued_bytes: 0,
            read_err: None,
            eof: false,
            stopped: false,
        }),
        Condvar::new(),
    ));

    let reader_shared = Arc::clone(&shared);
    let reader_handle = thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut scratch = Vec::with_capacity(MAX_VIDEO_PACKET_LEN);
        let mut nal_length_size = None;
        loop {
            if reader_shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped {
                return;
            }
            let budget = || {
                let st = reader_shared.0.lock().unwrap_or_else(|e| e.into_inner());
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
                    let bytes = message_queue_bytes(&msg);
                    let mut st = reader_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    if st.stopped {
                        return;
                    }
                    st.queued_items = st.queued_items.saturating_add(1);
                    st.queued_bytes = st.queued_bytes.saturating_add(bytes);
                    st.queue.push_back(msg);
                    reader_shared.1.notify_one();
                }
                Ok(None) => {
                    let mut st = reader_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.eof = true;
                    reader_shared.1.notify_one();
                    return;
                }
                Err(err) => {
                    #[cfg(feature = "test-hooks")]
                    let err_for_hook = err.clone();
                    {
                        let mut st = reader_shared.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.read_err = Some(err);
                        reader_shared.1.notify_one();
                    }
                    #[cfg(feature = "test-hooks")]
                    if let Some(ref hook) = on_reader_error {
                        hook(&err_for_hook);
                    }
                    return;
                }
            }
        }
    });

    loop {
        let next = {
            let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(err) = st.read_err.take() {
                    st.stopped = true;
                    break Err(err);
                }
                if let Some(msg) = st.queue.pop_front() {
                    break Ok(Some(msg));
                }
                if st.eof {
                    st.stopped = true;
                    break Ok(None);
                }
                st = shared.1.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };

        let msg = match next {
            Ok(Some(msg)) => msg,
            Ok(None) => {
                let _ = reader_handle.join();
                return Ok(());
            }
            Err(err) => {
                let code = err.to_error_code();
                if err.is_incompatible() {
                    let _ = writeln!(output, "ERR Incompatible");
                } else {
                    let _ = writeln!(output, "ERR {code:?}");
                }
                let _ = output.flush();
                let _ = reader_handle.join();
                return Err(Fail::new(code, "packet read"));
            }
        };

        let msg_bytes = message_queue_bytes(&msg);
        let is_eos = matches!(msg, PacketMessage::Eos { .. });
        #[cfg(feature = "test-hooks")]
        if let Some(ref mut hook) = on_before_decode {
            hook(&msg);
        }
        let handle_res = decoder.handle_message(&msg);

        {
            let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            st.queued_items = st.queued_items.saturating_sub(1);
            st.queued_bytes = st.queued_bytes.saturating_sub(msg_bytes);
            if handle_res.is_err() {
                st.stopped = true;
            }
        }

        match handle_res {
            Ok(frames) => {
                for frame in frames {
                    if let Some(mft) = decoder.mft() {
                        mft.pool().wait_fence(frame.fence_val);
                    }
                    if writeln!(output, "FRAME {}", frame.pts_us).is_err() {
                        shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
                        return Ok(());
                    }
                }
                if is_eos && writeln!(output, "EOS").is_err() {
                    shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
                    return Ok(());
                }
                if writeln!(output, "CREDIT 1 {msg_bytes}").is_err() || output.flush().is_err() {
                    shared.0.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
                    return Ok(());
                }
            }
            Err(fail) => {
                let _ = writeln!(output, "ERR {:?}", fail.code);
                let _ = output.flush();
                return Err(fail);
            }
        }
    }
}
