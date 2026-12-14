//! Consommateur du canal de paquets v1 côté `utsushi-decode` (sous-lot F.2a).
//!
//! Relie `utsushi_ipc::packet` (revalidation de session et bornes) à l'adaptateur Annex B ([`crate::annexb`])
//! et au décodeur MFT D3D11 ([`crate::mft`]). Zéro `unsafe`.

use utsushi_ipc::ErrorCode;
use utsushi_ipc::packet::{PacketMessage, PacketSession};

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
