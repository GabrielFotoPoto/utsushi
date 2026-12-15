//! Décodeur AAC (1 ou 2 canaux) via Media Foundation sous liste blanche MFT stricte (lot son S.2, menace 6).
//!
//! Exécuté exclusivement dans le processus audio confiné AppContainer `utsushi.audio` (D10, 0 capacité).
//! Seule la MFT système `Microsoft AAC Audio Decoder MFT` (`CLSID_CMSAACDecMFT`) est autorisée.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr;

use utsushi_ipc::ErrorCode;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_Float, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute, MFTEnumEx,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::GUID;

/// Nom amical exact de la MFT système Microsoft autorisée pour AAC (menace 6).
pub const ALLOWED_AAC_MFT_NAME: &str = "Microsoft AAC Audio Decoder MFT";

/// CLSID exact de la MFT système Microsoft autorisée pour AAC (`CLSID_CMSAACDecMFT`, menace 6).
pub const ALLOWED_AAC_MFT_CLSID: GUID = GUID::from_u128(0x32d186a7_218f_4c75_8876_dd77273a8999);

/// Vérifie qu'un candidat MFT AAC correspond exactement à la liste blanche (CLSID + nom amical).
pub fn is_allowed_aac_mft(clsid: Option<GUID>, friendly_name: Option<&str>) -> bool {
    clsid == Some(ALLOWED_AAC_MFT_CLSID) && friendly_name == Some(ALLOWED_AAC_MFT_NAME)
}

/// Construit le bloc `MF_MT_USER_DATA` attendu par `Microsoft AAC Audio Decoder MFT` pour du raw AAC-LC :
/// en-tête `HEAACWAVEINFO` de 12 octets (wPayloadType=0, wAudioProfileLevelIndication=0xFE, wStructType=0,
/// wReserved1=0, dwReserved2=0) suivi de l'`AudioSpecificConfig` issu de la boîte `esds` MP4.
pub fn build_aac_user_data(audio_specific_config: &[u8]) -> Vec<u8> {
    let mut user_data = Vec::with_capacity(12 + audio_specific_config.len());
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wPayloadType = 0 (raw AAC)
    user_data.extend_from_slice(&0x00FEu16.to_le_bytes()); // wAudioProfileLevelIndication = unspecified
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wStructType = 0
    user_data.extend_from_slice(&0u16.to_le_bytes()); // wReserved1 = 0
    user_data.extend_from_slice(&0u32.to_le_bytes()); // dwReserved2 = 0
    user_data.extend_from_slice(audio_specific_config);
    user_data
}

struct MfRuntimeGuard {
    com_inited: bool,
    mf_started: bool,
}

impl MfRuntimeGuard {
    fn init() -> Result<Self, ErrorCode> {
        // SAFETY : initialisation COM MTA et Media Foundation sans socket (C18 : MFSTARTUP_NOSOCKET).
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_inited = hr.is_ok();
        // SAFETY : MFStartup avec MFSTARTUP_NOSOCKET interdit toute initialisation Winsock par MF (C18).
        if unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_err() {
            if com_inited {
                unsafe { CoUninitialize() };
            }
            return Err(ErrorCode::DecoderFailed);
        }
        Ok(Self { com_inited, mf_started: true })
    }
}

impl Drop for MfRuntimeGuard {
    fn drop(&mut self) {
        if self.mf_started {
            // SAFETY : apparié avec `MFStartup` réussi.
            unsafe {
                let _ = MFShutdown();
            }
        }
        if self.com_inited {
            // SAFETY : apparié avec `CoInitializeEx` réussi.
            unsafe { CoUninitialize() };
        }
    }
}

/// Décodeur AAC stéréo/mono basé exclusivement sur `Microsoft AAC Audio Decoder MFT`.
pub struct MftAacDecoder {
    transform: IMFTransform,
    sample_rate: u32,
    channels: u8,
    mft_provides_samples: bool,
    min_output_bytes: u32,
    // Maintenu en dernier pour n'appeler MFShutdown/CoUninitialize qu'après libération de `transform`.
    _runtime: MfRuntimeGuard,
}

impl MftAacDecoder {
    /// Crée et configure le décodeur AAC Microsoft sous liste blanche MFT pour un flux 1 ou 2 canaux.
    pub fn new(sample_rate: u32, channels: u8, audio_specific_config: &[u8]) -> Result<Self, ErrorCode> {
        if channels == 0 || channels > 2 {
            return Err(ErrorCode::UnsupportedFormat);
        }
        let runtime = MfRuntimeGuard::init()?;
        let transform = activate_whitelisted_aac_mft()?;

        configure_input_type(&transform, sample_rate, channels, audio_specific_config)?;
        let (out_rate, out_channels) = configure_output_type(&transform, sample_rate, channels)?;
        let (mft_provides_samples, min_output_bytes) = query_output_stream_info(&transform)?;

        // SAFETY : notifications de démarrage de flux standard Media Foundation.
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        Ok(Self {
            transform,
            sample_rate: out_rate,
            channels: out_channels,
            mft_provides_samples,
            min_output_bytes,
            _runtime: runtime,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Décode un paquet raw AAC et ajoute les échantillons PCM f32 entrelacés à `out`.
    pub fn decode_packet(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        if packet.is_empty() {
            return Ok(());
        }
        let sample = create_input_sample(packet)?;
        // SAFETY : envoi du paquet AAC sur le flux d'entrée 0.
        let hr = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        match hr {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain_available(out)?;
                // SAFETY : nouvelle tentative après avoir vidé la sortie.
                unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(|_| ErrorCode::DecoderFailed)?;
            }
            Err(_) => return Err(ErrorCode::CorruptMedia),
        }
        self.drain_available(out)
    }

    /// Vide les derniers échantillons tamponnés en fin de flux.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        // SAFETY : signalement EOS + drainage de la MFT.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        self.drain_available(out)
    }

    /// Réinitialise l'état interne du décodeur lors d'un `Seek`.
    pub fn reset(&mut self) -> Result<(), ErrorCode> {
        // SAFETY : vidage synchrone de la MFT pour repartir proprement au nouvel instant.
        unsafe {
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|_| ErrorCode::DecoderFailed)?;
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(())
    }

    fn drain_available(&mut self, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
        loop {
            let sample = if self.mft_provides_samples {
                None
            } else {
                Some(create_output_sample(self.min_output_bytes.max(16 * 1024))?)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY : lecture d'un bloc décodé sur le flux de sortie 0.
            let res = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let produced = std::mem::ManuallyDrop::into_inner(buffers[0].pSample.clone());
            // Libère proprement les ManuallyDrop sans double-free.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut buffers[0].pSample);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pEvents);
            }
            match res {
                Ok(()) => {
                    if let Some(s) = produced {
                        extract_f32_samples(&s, out)?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (rate, ch) = configure_output_type(&self.transform, self.sample_rate, self.channels)?;
                    self.sample_rate = rate;
                    self.channels = ch;
                    let (prov, min_b) = query_output_stream_info(&self.transform)?;
                    self.mft_provides_samples = prov;
                    self.min_output_bytes = min_b;
                }
                Err(_) => return Err(ErrorCode::DecoderFailed),
            }
        }
    }
}

impl Drop for MftAacDecoder {
    fn drop(&mut self) {
        // SAFETY : notification de fin de streaming avant la libération COM de la MFT.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

fn activate_whitelisted_aac_mft() -> Result<IMFTransform, ErrorCode> {
    let input_type = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
    let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    // SAFETY : énumération des décodeurs audio locaux/synchrones enregistrés pour AAC.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input_type),
            None,
            &mut activates_ptr,
            &mut count,
        )
    }
    .map_err(|_| ErrorCode::DecoderFailed)?;

    let mut chosen: Option<IMFTransform> = None;
    if !activates_ptr.is_null() && count > 0 {
        // SAFETY : tableau de `count` pointeurs `IMFActivate` alloué par `MFTEnumEx` via COM.
        let slice = unsafe { std::slice::from_raw_parts_mut(activates_ptr, count as usize) };
        for slot in slice.iter_mut() {
            let Some(act) = slot.take() else {
                continue;
            };
            if chosen.is_none() {
                let clsid = unsafe { act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute) }.ok();
                let name = read_friendly_name(&act);
                if is_allowed_aac_mft(clsid, name.as_deref()) {
                    // SAFETY : activation de la seule MFT Microsoft AAC validée par la liste blanche.
                    if let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() } {
                        chosen = Some(mft);
                    }
                }
            }
        }
        // SAFETY : libère le tableau alloué par `MFTEnumEx`.
        unsafe { CoTaskMemFree(Some(activates_ptr.cast())) };
    }
    chosen.ok_or(ErrorCode::DecoderFailed)
}

fn read_friendly_name(act: &IMFActivate) -> Option<String> {
    let len = unsafe { act.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) }.ok()? as usize;
    if len == 0 || len > 256 {
        return None;
    }
    let mut buf = vec![0u16; len + 1];
    let mut written = 0u32;
    unsafe { act.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut written)) }.ok()?;
    let trimmed = &buf[..(written as usize).min(buf.len())];
    OsString::from_wide(trimmed).into_string().ok()
}

fn configure_input_type(
    transform: &IMFTransform,
    sample_rate: u32,
    channels: u8,
    audio_specific_config: &[u8],
) -> Result<(), ErrorCode> {
    // SAFETY : création et configuration d'un `IMFMediaType` d'entrée AAC raw.
    unsafe {
        let mt: IMFMediaType = MFCreateMediaType().map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels)).map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|_| ErrorCode::DecoderFailed)?;
        mt.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0xFE).map_err(|_| ErrorCode::DecoderFailed)?;
        let user_data = build_aac_user_data(audio_specific_config);
        mt.SetBlob(&MF_MT_USER_DATA, &user_data).map_err(|_| ErrorCode::DecoderFailed)?;
        transform.SetInputType(0, &mt, 0).map_err(|_| ErrorCode::DecoderFailed)?;
    }
    Ok(())
}

fn configure_output_type(
    transform: &IMFTransform,
    expected_rate: u32,
    expected_channels: u8,
) -> Result<(u32, u8), ErrorCode> {
    // Recherche d'un type de sortie `MFAudioFormat_Float` (PCM f32) proposé par la MFT.
    for idx in 0..32u32 {
        // SAFETY : énumération des types de sortie disponibles sur le flux 0.
        let Ok(mt) = (unsafe { transform.GetOutputAvailableType(0, idx) }) else {
            break;
        };
        let subtype = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok();
        if subtype != Some(MFAudioFormat_Float) {
            continue;
        }
        let rate = unsafe { mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.unwrap_or(expected_rate);
        let ch = unsafe { mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.unwrap_or(u32::from(expected_channels));
        if ch == 0 || ch > 2 {
            return Err(ErrorCode::UnsupportedFormat);
        }
        let block_align = ch * 4;
        unsafe {
            let _ = mt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 32);
            let _ = mt.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align);
            let _ = mt.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate.saturating_mul(block_align));
            if transform.SetOutputType(0, &mt, 0).is_ok() {
                return Ok((rate, ch as u8));
            }
        }
    }
    Err(ErrorCode::DecoderFailed)
}

fn query_output_stream_info(transform: &IMFTransform) -> Result<(bool, u32), ErrorCode> {
    // SAFETY : lecture des caractéristiques du flux de sortie 0.
    let info = unsafe { transform.GetOutputStreamInfo(0) }.map_err(|_| ErrorCode::DecoderFailed)?;
    let provides = (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
    Ok((provides, info.cbSize))
}

fn create_input_sample(packet: &[u8]) -> Result<IMFSample, ErrorCode> {
    let len = u32::try_from(packet.len()).map_err(|_| ErrorCode::LimitExceeded)?;
    // SAFETY : allocation d'un tampon mémoire MF de taille `len` et copie du paquet AAC.
    unsafe {
        let sample = MFCreateSample().map_err(|_| ErrorCode::DecoderFailed)?;
        let buf = MFCreateMemoryBuffer(len).map_err(|_| ErrorCode::DecoderFailed)?;
        let mut ptr: *mut u8 = ptr::null_mut();
        buf.Lock(&mut ptr, None, None).map_err(|_| ErrorCode::DecoderFailed)?;
        ptr::copy_nonoverlapping(packet.as_ptr(), ptr, packet.len());
        buf.Unlock().map_err(|_| ErrorCode::DecoderFailed)?;
        buf.SetCurrentLength(len).map_err(|_| ErrorCode::DecoderFailed)?;
        sample.AddBuffer(&buf).map_err(|_| ErrorCode::DecoderFailed)?;
        Ok(sample)
    }
}

fn create_output_sample(capacity: u32) -> Result<IMFSample, ErrorCode> {
    // SAFETY : allocation d'un tampon de sortie MF borné.
    unsafe {
        let sample = MFCreateSample().map_err(|_| ErrorCode::DecoderFailed)?;
        let buf = MFCreateMemoryBuffer(capacity).map_err(|_| ErrorCode::DecoderFailed)?;
        sample.AddBuffer(&buf).map_err(|_| ErrorCode::DecoderFailed)?;
        Ok(sample)
    }
}

fn extract_f32_samples(sample: &IMFSample, out: &mut Vec<f32>) -> Result<(), ErrorCode> {
    // SAFETY : lecture contiguë des octets PCM f32 produits par la MFT.
    unsafe {
        let buf = sample.ConvertToContiguousBuffer().map_err(|_| ErrorCode::DecoderFailed)?;
        let mut ptr: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut cur_len)).map_err(|_| ErrorCode::DecoderFailed)?;
        let bytes = std::slice::from_raw_parts(ptr, cur_len as usize);
        let (chunks, _) = bytes.as_chunks::<4>();
        out.reserve(chunks.len());
        for &c in chunks {
            let v = f32::from_le_bytes(c);
            if !v.is_finite() {
                let _ = buf.Unlock();
                return Err(ErrorCode::CorruptMedia);
            }
            out.push(v);
        }
        buf.Unlock().map_err(|_| ErrorCode::DecoderFailed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liste_blanche_mft_aac_n_accepte_que_clsid_et_nom_microsoft() {
        assert!(is_allowed_aac_mft(Some(ALLOWED_AAC_MFT_CLSID), Some(ALLOWED_AAC_MFT_NAME)));
        assert!(!is_allowed_aac_mft(Some(GUID::zeroed()), Some(ALLOWED_AAC_MFT_NAME)));
        assert!(!is_allowed_aac_mft(Some(ALLOWED_AAC_MFT_CLSID), Some("ThirdParty AAC Decoder")));
        assert!(!is_allowed_aac_mft(None, Some(ALLOWED_AAC_MFT_NAME)));
    }

    #[test]
    fn build_aac_user_data_prefixed_with_12_byte_heaacwaveinfo() {
        let asc = [0x11, 0x90];
        let data = build_aac_user_data(&asc);
        assert_eq!(data.len(), 14);
        assert_eq!(&data[0..2], &[0x00, 0x00]); // raw AAC payload
        assert_eq!(&data[2..4], &[0xFE, 0x00]); // profile level unspecified
        assert_eq!(&data[12..], &asc);
    }
}
