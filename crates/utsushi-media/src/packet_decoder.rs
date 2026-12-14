//! Consommateur du canal de paquets v1 côté `utsushi-decode` (sous-lot F.2a).
//!
//! Relie `utsushi_ipc::packet` (revalidation de session et bornes) à l'adaptateur Annex B ([`crate::annexb`])
//! et au décodeur MFT D3D11 ([`crate::mft`]). Zéro `unsafe`.

use std::io::{BufReader, Read, Write};

use utsushi_ipc::ErrorCode;
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketMessage, PacketSession, nal_length_size_from_codec_private,
    read_packet_message_with_scratch,
};

use crate::annexb::{CodecConfig, packet_to_annexb};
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
}

impl<'a> PacketDecoder<'a> {
    pub fn new(gpu: &'a Gpu) -> PacketDecoder<'a> {
        PacketDecoder {
            gpu,
            session: PacketSession::new(),
            config: None,
            mft: None,
            need_params: true,
            last_pts_us: None,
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
                match self.mft.as_mut() {
                    Some(mft)
                        if mft.codec() == init.codec && mft.width() == init.width && mft.height() == init.height =>
                    {
                        mft.reset_for_seek(self.gpu)?;
                    }
                    _ => {
                        self.mft = None;
                        self.mft = Some(MftDecoder::open(self.gpu, init.codec, init.width, init.height)?);
                    }
                }
                self.config = Some(config);
                self.need_params = true;
                self.last_pts_us = None;
                Ok(Vec::new())
            }
            PacketMessage::VideoPacket(pkt) => {
                let config = self.config.as_ref().ok_or_else(|| Fail::new(ErrorCode::Internal, "missing config"))?;
                let prepend = self.need_params || pkt.is_keyframe || pkt.discontinuity;
                let annexb = packet_to_annexb(config, &pkt.data, prepend)?;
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

/// Boucle processus fils du canal de paquets v1 (`utsushi-decode --luid <hex> --packet-channel`).
///
/// Lit les trames `PacketMessage` sur `input` via `read_packet_message_with_scratch` (revalidation
/// complète avant allocation), décode sur GPU D3D11 sans retour CPU (D2) et écrit sur `output` une
/// ligne par image décodée (`FRAME <pts_us>`), fin de flux (`EOS`) ou faute typée (`ERR <code>`).
pub fn run_packet_channel(luid: u64, input: impl Read, output: &mut impl Write) -> Result<(), Fail> {
    let gpu = Gpu::new(luid)?;
    let mut decoder = PacketDecoder::new(&gpu);
    let mut reader = BufReader::new(input);
    let mut scratch = Vec::with_capacity(256 * 1024);
    let mut nal_length_size = None;

    loop {
        let msg = match read_packet_message_with_scratch(
            &mut reader,
            &mut scratch,
            MAX_PACKET_QUEUE_ITEMS,
            MAX_PACKET_QUEUE_BYTES,
            nal_length_size,
        ) {
            Ok(Some(msg)) => msg,
            Ok(None) => return Ok(()),
            Err(err) => {
                let code = err.to_error_code();
                if err.is_incompatible() {
                    let _ = writeln!(output, "ERR Incompatible");
                } else {
                    let _ = writeln!(output, "ERR {code:?}");
                }
                let _ = output.flush();
                return Err(Fail::new(code, "packet read"));
            }
        };

        if let PacketMessage::StreamInit(ref init) = msg {
            nal_length_size = nal_length_size_from_codec_private(init.codec, &init.codec_private);
        }

        let is_eos = matches!(msg, PacketMessage::Eos { .. });
        match decoder.handle_message(&msg) {
            Ok(frames) => {
                for frame in frames {
                    if let Some(mft) = decoder.mft() {
                        mft.pool().wait_fence(frame.fence_val);
                    }
                    if writeln!(output, "FRAME {}", frame.pts_us).is_err() {
                        return Ok(());
                    }
                }
                if is_eos && writeln!(output, "EOS").is_err() {
                    return Ok(());
                }
                if output.flush().is_err() {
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
