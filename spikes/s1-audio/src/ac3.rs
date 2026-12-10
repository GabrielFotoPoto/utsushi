//! Decodage AC-3 / E-AC-3 avec oxideav-ac3, sortie f32 : soit depuis un flux elementaire (.ac3 / .eac3),
//! soit depuis des paquets fournis par un demultiplexeur Symphonia (MP4, MKV).
//! Symphonia 0.6.1 n'a aucun decodeur AC-3 : cette voie est le seul moyen 100 % Rust du spike.

use crate::decode::Decoded;
use oxideav_core::{CodecId, CodecParameters, Decoder, Demuxer, Error, Frame, Packet, SampleFormat, TimeBase};
use std::path::Path;

pub struct Ac3Sink {
    dec: Box<dyn Decoder>,
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

impl Ac3Sink {
    pub fn new(rate: u32, channels: Option<u16>) -> Result<Self, String> {
        let mut params = CodecParameters::audio(CodecId::new(oxideav_ac3::CODEC_ID_STR));
        params.sample_rate = Some(rate);
        params.channels = channels;
        params.sample_format = Some(SampleFormat::F32);
        let dec = oxideav_ac3::decoder::make_decoder(&params).map_err(|e| format!("decodeur ac3 : {e:?}"))?;
        Ok(Self {
            dec,
            rate,
            channels: channels.unwrap_or(0) as usize,
            samples: Vec::new(),
        })
    }

    /// Un paquet = une ou plusieurs trames de synchronisation.
    pub fn push(&mut self, data: &[u8]) -> Result<(), String> {
        let packet = Packet::new(0, TimeBase::new(1, self.rate as i64), data.to_vec());
        self.dec.send_packet(&packet).map_err(|e| format!("send_packet : {e:?}"))?;
        while let Ok(Frame::Audio(f)) = self.dec.receive_frame() {
            let bytes = &f.data[0];
            if self.channels == 0 && f.samples > 0 {
                self.channels = bytes.len() / 4 / f.samples as usize;
            }
            self.samples.extend(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Decoded, String> {
        if self.samples.is_empty() {
            return Err("aucun echantillon decode (ac3)".into());
        }
        Ok(Decoded {
            rate: self.rate,
            channels: self.channels,
            samples: self.samples,
            codec: "ac3/eac3 (oxideav-ac3)".into(),
        })
    }
}

pub fn decode_ac3_file(path: &Path) -> Result<Decoded, String> {
    let mut demux = oxideav_ac3::container::open_file_demuxer(path).map_err(|e| format!("demux ac3 : {e:?}"))?;
    let info = demux.streams().first().ok_or("aucun flux")?.params.clone();
    let mut sink = Ac3Sink::new(info.sample_rate.unwrap_or(48_000), info.channels)?;
    loop {
        match demux.next_packet() {
            Ok(p) => sink.push(&p.data)?,
            Err(Error::Eof) => break,
            Err(e) => return Err(format!("lecture ac3 : {e:?}")),
        }
    }
    sink.finish()
}
