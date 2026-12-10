//! Decodage d'un fichier audio vers f32 entrelace avec Symphonia ; erreur explicite si le codec
//! n'est pas couvert (jamais un silence). Le routage vers oxideav-ac3 est dans `ac3`.

use std::{fs::File, path::Path};
use symphonia::core::{
    codecs::audio::AudioDecoderOptions,
    codecs::audio::well_known::{CODEC_ID_AC3, CODEC_ID_EAC3},
    errors::Error,
    formats::FormatReader,
    formats::{FormatOptions, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};

pub struct Decoded {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
    pub codec: String,
}

pub fn decode_file(path: &Path) -> Result<Decoded, String> {
    let file = File::open(path).map_err(|e| format!("ouverture : {e}"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| format!("conteneur non reconnu : {e}"))?;
    let track = format.default_track(TrackType::Audio).ok_or("aucune piste audio")?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("parametres audio absents")?;
    let codec = format!("{:?}", params.codec);
    if params.codec == CODEC_ID_AC3 || params.codec == CODEC_ID_EAC3 {
        let (id, rate, ch) = (
            track.id,
            params.sample_rate.unwrap_or(48_000),
            params.channels.as_ref().map(|c| c.count() as u16),
        );
        return decode_ac3_packets(format.as_mut(), id, rate, ch);
    }
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| format!("codec non couvert ({codec}) : {e}"))?;
    let track_id = track.id;
    let (mut rate, mut channels, mut samples, mut tmp) = (0, 0, Vec::new(), Vec::<f32>::new());
    while let Some(packet) = format.next_packet().map_err(|e| format!("lecture : {e}"))? {
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                (rate, channels) = (buf.spec().rate(), buf.spec().channels().count());
                buf.copy_to_vec_interleaved(&mut tmp);
                samples.extend_from_slice(&tmp);
            }
            Err(Error::DecodeError(_)) => continue, // paquet corrompu : on saute, le reste est decode
            Err(e) => return Err(format!("decodage : {e}")),
        }
    }
    if samples.is_empty() {
        return Err(format!("aucun echantillon decode ({codec})"));
    }
    Ok(Decoded {
        rate,
        channels,
        samples,
        codec,
    })
}

/// AC-3 / E-AC-3 dans MP4 ou MKV : Symphonia demultiplexe, oxideav-ac3 decode.
fn decode_ac3_packets(format: &mut dyn FormatReader, track_id: u32, rate: u32, channels: Option<u16>) -> Result<Decoded, String> {
    let mut sink = crate::ac3::Ac3Sink::new(rate, channels)?;
    while let Some(packet) = format.next_packet().map_err(|e| format!("lecture : {e}"))? {
        if packet.track_id == track_id {
            sink.push(&packet.data)?;
        }
    }
    sink.finish()
}
