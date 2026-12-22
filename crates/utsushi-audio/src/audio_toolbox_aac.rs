//! Décodeur AAC (1, 2 ou 6 canaux) du système, par AudioToolbox (`AudioConverter`), sur macOS.
//!
//! Exécuté exclusivement dans le fils audio confiné : hors de son profil, AudioToolbox fait tomber le processus (constaté
//! en M.1). Même contrat que `mft_aac` sous Windows, avec la même sortie : PCM f32 entrelacé, 5.1 dans l'ordre
//! FL FR FC LFE Ls Rs.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{self, NonNull};

use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterNew, AudioConverterRef, AudioConverterReset,
    AudioConverterSetProperty, AudioFormatGetProperty, AudioFormatInfo, kAudioConverterDecompressionMagicCookie,
    kAudioConverterInputChannelLayout, kAudioConverterOutputChannelLayout, kAudioFormatProperty_FormatList,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioChannelLayout, AudioChannelLayoutTag, AudioStreamBasicDescription,
    AudioStreamPacketDescription, kAudioChannelLayoutTag_AAC_5_1, kAudioChannelLayoutTag_MPEG_5_1_A,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
};
use utsushi_ipc::ErrorCode;

use crate::decode::{aac_channels_from_asc, is_he_aac_asc};

/// Nom annoncé au principal.
pub const DECODER_NAME: &str = "audiotoolbox-aac";

/// Trames demandées à chaque appel : un paquet AAC en rend 1024, 2048 en HE-AAC.
const FRAMES_PER_CALL: usize = 2048;
/// Un paquet rend au plus quelques milliers de trames ; au-delà, le convertisseur boucle.
const MAX_CALLS_PER_PACKET: usize = 8;
/// Réponse du rappel d'entrée quand le paquet est consommé : le convertisseur la rend telle quelle et reste utilisable.
const NO_MORE_INPUT: i32 = i32::from_be_bytes(*b"Umor");
/// Formats lus au plus dans la liste du système, du meilleur au moins bon.
const MAX_FORMATS: usize = 8;

/// `AudioFormatListItem` d'AudioFormat.h, absent de `objc2-audio-toolbox`.
#[repr(C)]
#[derive(Clone, Copy)]
struct AudioFormatListItem {
    format: AudioStreamBasicDescription,
    layout: AudioChannelLayoutTag,
}

/// Convertisseur AAC vers PCM.
pub struct AudioToolboxAacDecoder {
    converter: AudioConverterRef,
    sample_rate: u32,
    channels: u8,
    input: Input,
}

/// Le paquet en cours, lu par le rappel d'entrée. Ses octets restent en place jusqu'au paquet suivant.
#[derive(Default)]
struct Input {
    packet: Vec<u8>,
    description: Option<AudioStreamPacketDescription>,
    is_pending: bool,
    channels: u32,
}

impl AudioToolboxAacDecoder {
    /// `audio_specific_config` vient du conteneur (non fiable) ; il peut être vide en mono ou stéréo.
    pub fn new(sample_rate: u32, channels: u8, audio_specific_config: &[u8]) -> Result<Self, ErrorCode> {
        let config = audio_specific_config;
        if !matches!(channels, 1 | 2 | 6) || (channels > 2 && (config.is_empty() || is_he_aac_asc(config))) {
            return Err(ErrorCode::UnsupportedAudio);
        }
        if !config.is_empty() && aac_channels_from_asc(config) != Some(channels) {
            return Err(ErrorCode::UnsupportedAudio);
        }
        let cookie = if config.is_empty() { Vec::new() } else { es_descriptor(config)? };
        let input_format = best_format(sample_rate, channels, &cookie)?;
        // Le HE-AAC v2 annonce un canal et en rend deux.
        let output_channels = u8::try_from(input_format.mChannelsPerFrame).map_err(|_| ErrorCode::UnsupportedAudio)?;
        let output_rate = input_format.mSampleRate as u32;
        if output_channels < channels || !matches!(output_channels, 1 | 2 | 6) || output_rate == 0 {
            return Err(ErrorCode::UnsupportedAudio);
        }
        let output_format = pcm_format(output_rate, output_channels);
        let mut converter: AudioConverterRef = ptr::null_mut();
        // SAFETY : formats complets et vivants pendant l'appel ; le convertisseur rendu est libéré par `Drop`.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&input_format),
                NonNull::from(&output_format),
                NonNull::from(&mut converter),
            )
        };
        if status != 0 || converter.is_null() {
            return Err(ErrorCode::UnsupportedAudio);
        }
        let input = Input { channels: input_format.mChannelsPerFrame, ..Input::default() };
        let decoder = Self { converter, sample_rate: output_rate, channels: output_channels, input };
        if !cookie.is_empty() {
            decoder.set_property(kAudioConverterDecompressionMagicCookie, &cookie)?;
        }
        if output_channels == 6 {
            // L'AAC range ses canaux C L R Ls Rs LFE ; le reste du lecteur attend L R C LFE Ls Rs.
            decoder.set_layout(kAudioConverterInputChannelLayout, kAudioChannelLayoutTag_AAC_5_1)?;
            decoder.set_layout(kAudioConverterOutputChannelLayout, kAudioChannelLayoutTag_MPEG_5_1_A)?;
        }
        Ok(decoder)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Décode un paquet AAC brut et ajoute ses échantillons f32 entrelacés à `out`.
    pub fn decode_packet(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        if packet.is_empty() {
            return Ok(());
        }
        let len = u32::try_from(packet.len()).map_err(|_| ErrorCode::LimitExceeded)?;
        self.input.packet.clear();
        self.input.packet.extend_from_slice(packet);
        self.input.description =
            Some(AudioStreamPacketDescription { mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: len });
        self.input.is_pending = true;
        for _ in 0..MAX_CALLS_PER_PACKET {
            if self.pull(out)? < FRAMES_PER_CALL {
                return Ok(());
            }
        }
        Err(ErrorCode::DecoderFailed)
    }

    /// Rien ne reste dans le convertisseur : chaque paquet est rendu entier par [`Self::decode_packet`].
    pub fn finish(&mut self, _out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        Ok(())
    }

    /// Oublie les paquets précédents, avant un saut.
    pub fn reset(&mut self) -> Result<(), ErrorCode> {
        self.input.is_pending = false;
        // SAFETY : convertisseur vivant.
        if unsafe { AudioConverterReset(self.converter) } == 0 { Ok(()) } else { Err(ErrorCode::DecoderFailed) }
    }

    /// Un appel au convertisseur ; rend le nombre de trames produites.
    fn pull(&mut self, out: &mut Vec<f32>) -> Result<usize, ErrorCode> {
        let channels = usize::from(self.channels);
        let start = out.len();
        out.resize(start + FRAMES_PER_CALL * channels, 0.0);
        let room = &mut out[start..];
        let mut buffers = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: u32::from(self.channels),
                mDataByteSize: size_of_val(room) as u32,
                mData: room.as_mut_ptr().cast(),
            }],
        };
        let mut frames = FRAMES_PER_CALL as u32;
        // SAFETY : convertisseur vivant ; `feed` reçoit `self.input`, que rien d'autre ne touche pendant l'appel ; la sortie
        // annonce sa taille réelle.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(feed),
                ptr::from_mut(&mut self.input).cast(),
                NonNull::from(&mut frames),
                NonNull::from(&mut buffers),
                ptr::null_mut(),
            )
        };
        let frames = (frames as usize).min(FRAMES_PER_CALL);
        out.truncate(start + frames * channels);
        match status {
            0 | NO_MORE_INPUT => Ok(frames),
            _ => {
                out.truncate(start);
                Err(ErrorCode::CorruptMedia)
            }
        }
    }

    fn set_layout(&self, property: u32, tag: AudioChannelLayoutTag) -> Result<(), ErrorCode> {
        // SAFETY : structure C dont tous les champs admettent zéro.
        let mut layout: AudioChannelLayout = unsafe { std::mem::zeroed() };
        layout.mChannelLayoutTag = tag;
        // SAFETY : vue en octets d'une structure C initialisée en entier.
        let bytes =
            unsafe { std::slice::from_raw_parts(ptr::from_ref(&layout).cast::<u8>(), size_of::<AudioChannelLayout>()) };
        self.set_property(property, bytes)
    }

    fn set_property(&self, property: u32, value: &[u8]) -> Result<(), ErrorCode> {
        let data = NonNull::from(value).cast::<c_void>();
        // SAFETY : convertisseur vivant ; la valeur, copiée par l'appel, porte sa taille réelle.
        let status = unsafe { AudioConverterSetProperty(self.converter, property, value.len() as u32, data) };
        if status == 0 { Ok(()) } else { Err(ErrorCode::UnsupportedAudio) }
    }
}

impl Drop for AudioToolboxAacDecoder {
    fn drop(&mut self) {
        // SAFETY : convertisseur créé par `new`, libéré une seule fois.
        unsafe {
            AudioConverterDispose(self.converter);
        }
    }
}

/// Donne au convertisseur le paquet en cours, une seule fois.
unsafe extern "C-unwind" fn feed(
    _converter: AudioConverterRef,
    packets: NonNull<u32>,
    data: NonNull<AudioBufferList>,
    descriptions: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY : `user` est l'`Input` passé par `pull`, seul à y toucher ; les autres pointeurs sont ceux du convertisseur.
    unsafe {
        let input = &mut *user.cast::<Input>();
        let Some(description) = input.description.as_mut().filter(|_| input.is_pending) else {
            *packets.as_ptr() = 0;
            return NO_MORE_INPUT;
        };
        input.is_pending = false;
        *packets.as_ptr() = 1;
        (*data.as_ptr()).mBuffers[0] = AudioBuffer {
            mNumberChannels: input.channels,
            mDataByteSize: description.mDataByteSize,
            mData: input.packet.as_mut_ptr().cast(),
        };
        if !descriptions.is_null() {
            *descriptions = description;
        }
    }
    0
}

fn aac_format(sample_rate: u32, channels: u8) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: f64::from(sample_rate),
        mFormatID: kAudioFormatMPEG4AAC,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: 1024,
        mBytesPerFrame: 0,
        mChannelsPerFrame: u32::from(channels),
        mBitsPerChannel: 0,
        mReserved: 0,
    }
}

fn pcm_format(sample_rate: u32, channels: u8) -> AudioStreamBasicDescription {
    let bytes_per_frame = u32::from(channels) * size_of::<f32>() as u32;
    AudioStreamBasicDescription {
        mSampleRate: f64::from(sample_rate),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: bytes_per_frame,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes_per_frame,
        mChannelsPerFrame: u32::from(channels),
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// Le meilleur format que le système sait lire pour ce flux : la configuration peut cacher du HE-AAC, au débit double.
fn best_format(sample_rate: u32, channels: u8, cookie: &[u8]) -> Result<AudioStreamBasicDescription, ErrorCode> {
    let declared = aac_format(sample_rate, channels);
    if cookie.is_empty() {
        return Ok(declared);
    }
    let info = AudioFormatInfo {
        mASBD: declared,
        mMagicCookie: NonNull::from(cookie).cast(),
        mMagicCookieSize: cookie.len() as u32,
    };
    // SAFETY : tableau de structures C dont tous les champs admettent zéro.
    let mut formats: [AudioFormatListItem; MAX_FORMATS] = unsafe { std::mem::zeroed() };
    let mut size = size_of_val(&formats) as u32;
    // SAFETY : `info` et `cookie` vivent pendant l'appel ; `size` annonce la taille réelle du tableau.
    let status = unsafe {
        AudioFormatGetProperty(
            kAudioFormatProperty_FormatList,
            size_of::<AudioFormatInfo>() as u32,
            ptr::from_ref(&info).cast(),
            &mut size,
            formats.as_mut_ptr().cast(),
        )
    };
    if status != 0 || (size as usize) < size_of::<AudioFormatListItem>() {
        return Err(ErrorCode::UnsupportedAudio);
    }
    Ok(formats[0].format)
}

/// Descripteur `ES_Descriptor` (ISO/IEC 14496-1) autour de la configuration : la forme qu'attend AudioToolbox.
fn es_descriptor(config: &[u8]) -> Result<Vec<u8>, ErrorCode> {
    // Longueurs codées sur un octet : une configuration AAC en fait quelques-uns.
    let descriptor = |tag: u8, body: &[u8]| -> Result<Vec<u8>, ErrorCode> {
        let len = u8::try_from(body.len()).ok().filter(|len| *len < 0x80).ok_or(ErrorCode::UnsupportedAudio)?;
        Ok([&[tag, len], body].concat())
    };
    let specific = descriptor(0x05, config)?;
    // Objet 0x40 (audio MPEG-4), flux audio, tampon et débits non renseignés.
    let decoder = descriptor(0x04, &[&[0x40, 0x15][..], &[0; 11], &specific].concat())?;
    let sync = descriptor(0x06, &[0x02])?;
    descriptor(0x03, &[&[0, 0, 0][..], &decoder, &sync].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AAC-LC 48 kHz stéréo.
    const STEREO: [u8; 2] = [0x11, 0x90];

    #[test]
    fn unsupported_or_contradictory_configurations_are_refused() {
        for (channels, config) in [
            (3, &[][..]),
            (6, &[]),
            (1, &STEREO),
            (6, &[0x29, 0xB0]),
            (8, &[0x11, 0xB8]),
            (2, &[0x11]),
            (2, &[0xF8, 0x00]),
            // 7 350 Hz et 500 kHz, que le reste du lecteur refuse.
            (2, &[0x16, 0x10]),
            (2, &[0x17, 0x83, 0xD0, 0x90, 0x10]),
        ] {
            let refused = AudioToolboxAacDecoder::new(48_000, channels, config).err();
            assert_eq!(refused, Some(ErrorCode::UnsupportedAudio), "{channels} {config:?}");
        }
        assert_eq!(es_descriptor(&[0; 200]).err(), Some(ErrorCode::UnsupportedAudio));
    }

    #[test]
    fn garbage_packets_end_in_an_error_or_silence_but_never_in_a_crash() {
        let mut decoder = AudioToolboxAacDecoder::new(48_000, 2, &STEREO).unwrap();
        let mut noise = 0x1234_5678_u32;
        for len in 1..400 {
            let packet: Vec<u8> = (0..len)
                .map(|_| {
                    noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (noise >> 24) as u8
                })
                .collect();
            let mut out = Vec::new();
            if decoder.decode_packet(&packet, &mut out).is_err() {
                assert!(out.is_empty());
                decoder.reset().unwrap();
            }
            assert!(out.len() <= FRAMES_PER_CALL * MAX_CALLS_PER_PACKET * 2);
        }
    }
}
