//! Alimentation directe d'une MFT de decodage video Media Foundation (H.264 / HEVC)
//! en mode D3D11 DXVA (sans retour CPU, D2) avec flush (seek) et drain (EOS).

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;

use utsushi_media::gpu::{Gpu, Pool, Region};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, Interface, PWSTR};

use crate::annexb::VideoCodec;

/// Image GPU decodee et copiee dans le pool partage D3D11.
#[derive(Debug, Clone, Copy)]
pub struct DecodedFrame {
    pub pts_us: i64,
}

pub struct MftDecoder {
    mft: IMFTransform,
    pub friendly_name: String,
    pub d3d11_aware: bool,
    pub width: u32,
    pub height: u32,
    pool: Pool,
    fence_val: u64,
    slot: usize,
}

impl MftDecoder {
    pub fn open(gpu: &Gpu, codec: VideoCodec, width: u32, height: u32) -> Result<Self, String> {
        let subtype = match codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };

        // SAFETY : appels COM / Media Foundation locaux, pointeurs liberes avant retour.
        unsafe {
            let input_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
            let flags = MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER;

            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input_info), None, &mut activates, &mut count)
                .map_err(|e| format!("MFTEnumEx: {e}"))?;

            if count == 0 || activates.is_null() {
                return Err(format!("aucune MFT installee pour {codec:?} (extension systeme absente)"));
            }

            let slice = std::slice::from_raw_parts(activates, count as usize);
            let mut chosen: Option<(IMFTransform, String, bool)> = None;
            let mut last_err = String::from("aucune MFT D3D11 compatible");

            for item in slice {
                let Some(act) = item else { continue };
                let name = read_friendly_name(act);
                let Ok(mft) = act.ActivateObject::<IMFTransform>() else {
                    last_err = format!("echec ActivateObject sur {name}");
                    continue;
                };
                let d3d11_aware =
                    mft.GetAttributes().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE)).map(|v| v != 0).unwrap_or(false);
                if !d3d11_aware {
                    last_err = format!("MFT {name} non D3D11-aware");
                    continue;
                }
                let mgr_raw = gpu.device_manager().as_raw() as usize;
                if let Err(e) = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_raw) {
                    last_err = format!("SET_D3D_MANAGER refuse sur {name}: {e}");
                    continue;
                }
                chosen = Some((mft, name, d3d11_aware));
                break;
            }

            for act in slice.iter().flatten() {
                let _ = act.ShutdownObject();
            }
            CoTaskMemFree(Some(activates.cast()));

            let (mft, friendly_name, d3d11_aware) = chosen.ok_or(last_err)?;

            // Configure le type d'entree.
            let in_type: IMFMediaType = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType in: {e}"))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("in major: {e}"))?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(|e| format!("in subtype: {e}"))?;
            let frame_size = (u64::from(width) << 32) | u64::from(height);
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size).map_err(|e| format!("in frame size: {e}"))?;
            mft.SetInputType(0, &in_type, 0).map_err(|e| format!("SetInputType: {e}"))?;

            // Selectionne NV12 en sortie.
            let (out_w, out_h) = select_nv12_output(&mft, width, height)?;

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| format!("BEGIN_STREAMING: {e}"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| format!("START_OF_STREAM: {e}"))?;

            let pool = gpu.create_pool(out_w, out_h, 5).map_err(|e| format!("create_pool: {e:?}"))?;

            Ok(Self { mft, friendly_name, d3d11_aware, width: out_w, height: out_h, pool, fence_val: 0, slot: 0 })
        }
    }

    /// Envoie un paquet Annex B a la MFT et collecte toutes les images GPU disponibles.
    pub fn push_packet(&mut self, gpu: &Gpu, annexb: &[u8], pts_us: i64) -> Result<Vec<DecodedFrame>, String> {
        let mut frames = Vec::new();
        // SAFETY : COM / Media Foundation, le buffer est copie puis libere avec l'IMFSample.
        unsafe {
            let sample: IMFSample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let buffer = MFCreateMemoryBuffer(u32::try_from(annexb.len()).map_err(|_| "paquet > u32")?)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None).map_err(|e| format!("buffer Lock: {e}"))?;
            std::ptr::copy_nonoverlapping(annexb.as_ptr(), ptr, annexb.len());
            buffer.Unlock().map_err(|e| format!("buffer Unlock: {e}"))?;
            buffer.SetCurrentLength(annexb.len() as u32).map_err(|e| format!("SetCurrentLength: {e}"))?;
            sample.AddBuffer(&buffer).map_err(|e| format!("AddBuffer: {e}"))?;
            sample.SetSampleTime(pts_us.saturating_mul(10)).map_err(|e| format!("SetSampleTime: {e}"))?;

            loop {
                match self.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        self.collect_outputs(gpu, &mut frames)?;
                    }
                    Err(e) => return Err(format!("ProcessInput: {e}")),
                }
            }
            self.collect_outputs(gpu, &mut frames)?;
        }
        Ok(frames)
    }

    /// Purge la MFT lors d'un seek (sans la recreer).
    pub fn flush(&mut self) -> Result<(), String> {
        // SAFETY : COM / Media Foundation.
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|e| format!("COMMAND_FLUSH: {e}"))?;
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| format!("START_OF_STREAM post-flush: {e}"))?;
        }
        Ok(())
    }

    /// Draine les dernieres images en attente en fin de flux (EOS).
    pub fn drain(&mut self, gpu: &Gpu) -> Result<Vec<DecodedFrame>, String> {
        let mut frames = Vec::new();
        // SAFETY : COM / Media Foundation.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| format!("COMMAND_DRAIN: {e}"))?;
            self.collect_outputs(gpu, &mut frames)?;
        }
        Ok(frames)
    }

    unsafe fn collect_outputs(&mut self, gpu: &Gpu, out: &mut Vec<DecodedFrame>) -> Result<(), String> {
        loop {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            let res = unsafe { self.mft.ProcessOutput(0, &mut buffers, &mut status) };
            // Libere les pointeurs COM retournes quoi qu'il arrive.
            let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut buffers[0].pEvents) };

            match res {
                Ok(()) => {
                    if let Some(sample) = sample {
                        let frame = unsafe { self.verify_and_copy_gpu_sample(gpu, &sample)? };
                        out.push(frame);
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (new_w, new_h) = unsafe { select_nv12_output(&self.mft, self.width, self.height)? };
                    if new_w != self.width || new_h != self.height {
                        self.pool =
                            gpu.create_pool(new_w, new_h, 5).map_err(|err| format!("recreate_pool: {err:?}"))?;
                        self.width = new_w;
                        self.height = new_h;
                    }
                }
                Err(e) => return Err(format!("ProcessOutput: {e}")),
            }
        }
        Ok(())
    }

    /// Verifie que la sortie est une texture GPU NV12 (D2, sans retour CPU) et copie vers le pool partage.
    unsafe fn verify_and_copy_gpu_sample(&mut self, gpu: &Gpu, sample: &IMFSample) -> Result<DecodedFrame, String> {
        let pts_hns = unsafe { sample.GetSampleTime().unwrap_or(0) };
        let pts_us = pts_hns / 10;

        let buffer = unsafe { sample.GetBufferByIndex(0).map_err(|e| format!("GetBufferByIndex: {e}"))? };
        let dxgi: IMFDXGIBuffer =
            buffer.cast().map_err(|_| "sortie MFT non GPU (IMFDXGIBuffer absent : violation D2)".to_string())?;
        let mut raw = std::ptr::null_mut();
        unsafe { dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).map_err(|e| format!("GetResource: {e}"))? };
        let texture = unsafe { ID3D11Texture2D::from_raw(raw) };
        let subresource = unsafe { dxgi.GetSubresourceIndex().map_err(|e| format!("GetSubresourceIndex: {e}"))? };

        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_NV12 {
            return Err(format!("format texture inattendu: {:?}", desc.Format));
        }

        let copy_w = self.width.min(desc.Width);
        let copy_h = self.height.min(desc.Height);
        let region = Region { x: 0, y: 0, width: copy_w, height: copy_h };
        self.fence_val = self.fence_val.saturating_add(1);
        let slot = self.slot % self.pool.len();
        self.slot = self.slot.saturating_add(1);

        gpu.copy_and_signal(&self.pool, slot, &texture, subresource, region, self.fence_val)
            .map_err(|e| format!("copy_and_signal: {e:?}"))?;

        Ok(DecodedFrame { pts_us })
    }
}

unsafe fn select_nv12_output(mft: &IMFTransform, fallback_w: u32, fallback_h: u32) -> Result<(u32, u32), String> {
    let mut idx = 0u32;
    loop {
        let media_type = match unsafe { mft.GetOutputAvailableType(0, idx) } {
            Ok(t) => t,
            Err(_) => return Err("aucun type de sortie NV12 disponible sur la MFT".into()),
        };
        let subtype: GUID = unsafe { media_type.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() };
        if subtype == MFVideoFormat_NV12 {
            unsafe { mft.SetOutputType(0, &media_type, 0).map_err(|e| format!("SetOutputType NV12: {e}"))? };
            let packed = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0) };
            let w = (packed >> 32) as u32;
            let h = (packed & 0xFFFF_FFFF) as u32;
            return Ok((if w > 0 { w } else { fallback_w }, if h > 0 { h } else { fallback_h }));
        }
        idx += 1;
    }
}

unsafe fn read_friendly_name(act: &IMFActivate) -> String {
    let mut ptr = PWSTR::null();
    let mut len = 0u32;
    if unsafe { act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len) }.is_ok() && !ptr.is_null() {
        let s = unsafe { ptr.to_string().unwrap_or_default() };
        unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
        s
    } else {
        String::from("<inconnu>")
    }
}
