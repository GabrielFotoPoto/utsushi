//! Cote fils : D3D11 + Media Foundation (par poignee de fichier, zero chemin) + pool NV12 partage
//! (`CreateSharedHandle`) + fence partagee (`ID3D11Fence`), identique a `crates/utsushi-media`.

use std::ffi::c_void;
use std::sync::Arc;

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, IDXGIAdapter1, IDXGIFactory4, IDXGIResource1,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceReaderEx,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SA_D3D11_AWARE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateMFByteStreamOnStreamEx, MFCreateMediaType,
    MFCreateSourceReaderFromByteStream, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
    MFVideoFormat_NV12,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{GUID, Interface};

use crate::handle_stream::{HandleStream, OwnedFile};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
pub const POOL_SLOTS: usize = 3;

pub struct Runtime;

impl Runtime {
    pub fn start() -> Result<Self, String> {
        // SAFETY : initialisation COM MTA et Media Foundation (mode NOSOCKET).
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| format!("CoInitializeEx: {e}"))?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                CoUninitialize();
                return Err(format!("MFStartup: {e}"));
            }
        }
        Ok(Self)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY : fermeture symetrique de MF et COM.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub struct GpuChild {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    context4: ID3D11DeviceContext4,
    _manager: IMFDXGIDeviceManager,
    attributes: IMFAttributes,
}

pub struct SharedHandle(pub HANDLE);

impl Drop for SharedHandle {
    fn drop(&mut self) {
        // SAFETY : poignee NT partagee possedee par le pool.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Pool {
    pub textures: Vec<ID3D11Texture2D>,
    pub handles: Vec<SharedHandle>,
    pub fence: ID3D11Fence,
    pub fence_handle: SharedHandle,
    pub width: u32,
    pub height: u32,
}

impl GpuChild {
    pub fn new(luid: u64) -> Result<Self, String> {
        // SAFETY : creation DXGI + D3D11 + IMFDXGIDeviceManager identique a `crates/utsushi-media/src/gpu.rs`.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 })
                .map_err(|e| format!("EnumAdapterByLuid: {e}"))?;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("d3d11 device missing")?;
            let context = context.ok_or("d3d11 context missing")?;
            let mt: ID3D11Multithread = device.cast().map_err(|e| format!("multithread: {e}"))?;
            let _ = mt.SetMultithreadProtected(true);
            let context4: ID3D11DeviceContext4 = context.cast().map_err(|e| format!("context4: {e}"))?;

            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)
                .map_err(|e| format!("MFCreateDXGIDeviceManager: {e}"))?;
            let manager = manager.ok_or("dxgi manager missing")?;
            manager.ResetDevice(&device, token).map_err(|e| format!("ResetDevice: {e}"))?;

            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3).map_err(|e| format!("MFCreateAttributes: {e}"))?;
            let attributes = attributes.ok_or("attributes missing")?;
            attributes
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)
                .and_then(|()| attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1))
                .map_err(|e| format!("reader attributes: {e}"))?;

            Ok(Self { device, context, context4, _manager: manager, attributes })
        }
    }

    pub fn create_pool(&self, width: u32, height: u32) -> Result<Pool, String> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        let mut textures = Vec::with_capacity(POOL_SLOTS);
        let mut handles = Vec::with_capacity(POOL_SLOTS);
        // SAFETY : creation des textures NV12 et de la fence partagees avec `SECURITY_ATTRIBUTES = None`
        // (exactement comme `crates/utsushi-media/src/gpu.rs:179-192`).
        unsafe {
            for _ in 0..POOL_SLOTS {
                let mut texture = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .map_err(|e| format!("CreateTexture2D: {e}"))?;
                let texture = texture.ok_or("texture missing")?;
                let resource: IDXGIResource1 = texture.cast().map_err(|e| format!("IDXGIResource1: {e}"))?;
                let handle = resource
                    .CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)
                    .map_err(|e| format!("texture CreateSharedHandle: {e}"))?;
                handles.push(SharedHandle(handle));
                textures.push(texture);
            }
            let device5: ID3D11Device5 = self.device.cast().map_err(|e| format!("ID3D11Device5: {e}"))?;
            let mut fence: Option<ID3D11Fence> = None;
            device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence).map_err(|e| format!("CreateFence: {e}"))?;
            let fence = fence.ok_or("fence missing")?;
            let fence_handle = fence
                .CreateSharedHandle(None, GENERIC_ALL.0, None)
                .map_err(|e| format!("fence CreateSharedHandle: {e}"))?;
            Ok(Pool { textures, handles, fence, fence_handle: SharedHandle(fence_handle), width, height })
        }
    }

    pub fn open_reader(&self, file: Arc<OwnedFile>, start_pos_100ns: Option<i64>) -> Result<DecodedReader, String> {
        // SAFETY : COM / Media Foundation sur `HandleStream` (poignee sans chemin).
        unsafe {
            let istream = HandleStream::into_istream(file);
            let byte_stream =
                MFCreateMFByteStreamOnStreamEx(&istream).map_err(|e| format!("MFCreateMFByteStreamOnStreamEx: {e}"))?;
            let reader = MFCreateSourceReaderFromByteStream(&byte_stream, &self.attributes)
                .map_err(|e| format!("MFCreateSourceReaderFromByteStream: {e}"))?;
            reader.SetStreamSelection(ALL_STREAMS, false).map_err(|e| format!("deselect all: {e}"))?;
            reader.SetStreamSelection(FIRST_VIDEO, true).map_err(|e| format!("select video: {e}"))?;

            let want: IMFMediaType = MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| format!("set major: {e}"))?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| format!("set nv12: {e}"))?;
            reader
                .SetCurrentMediaType(FIRST_VIDEO, None, &want)
                .map_err(|e| format!("SetCurrentMediaType NV12: {e}"))?;

            if let Some(pos) = start_pos_100ns {
                let pv = PROPVARIANT::from(pos);
                reader
                    .SetCurrentPosition(&GUID::zeroed(), &pv)
                    .map_err(|e| format!("SetCurrentPosition({pos}): {e}"))?;
            }

            let d3d11_aware = query_d3d11_aware(&reader);
            let (first_sample, first_pts) =
                read_next_sample(&reader)?.ok_or_else(|| "aucune image decodee".to_string())?;
            let cur_type = reader.GetCurrentMediaType(FIRST_VIDEO).map_err(|e| format!("GetCurrentMediaType: {e}"))?;
            let packed = cur_type.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| format!("MF_MT_FRAME_SIZE: {e}"))?;
            let width = (packed >> 32) as u32;
            let height = (packed & 0xFFFF_FFFF) as u32;

            Ok(DecodedReader { reader, width, height, d3d11_aware, primed: Some((first_sample, first_pts)) })
        }
    }

    pub fn copy_sample_to_pool(
        &self,
        pool: &Pool,
        slot: usize,
        sample: &IMFSample,
        fence_value: u64,
    ) -> Result<(), String> {
        // SAFETY : extraction obligatoire de `IMFDXGIBuffer` (0 repli CPU, D2) puis copie GPU -> GPU + Signal.
        unsafe {
            let buf = sample.GetBufferByIndex(0).map_err(|e| format!("GetBufferByIndex: {e}"))?;
            let dxgi: IMFDXGIBuffer =
                buf.cast().map_err(|_| "REPLI_CPU: sample n est pas un IMFDXGIBuffer".to_string())?;
            let mut raw: *mut c_void = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)
                .map_err(|e| format!("IMFDXGIBuffer::GetResource: {e}"))?;
            let src = ID3D11Texture2D::from_raw(raw);
            let sub = dxgi.GetSubresourceIndex().map_err(|e| format!("GetSubresourceIndex: {e}"))?;
            let mut src_desc = Default::default();
            src.GetDesc(&mut src_desc);
            if src_desc.Format != DXGI_FORMAT_NV12 {
                return Err(format!("format inattendu: {:?}", src_desc.Format));
            }
            let area = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: pool.width.min(src_desc.Width),
                bottom: pool.height.min(src_desc.Height),
                back: 1,
            };
            let target = &pool.textures[slot];
            self.context.CopySubresourceRegion(target, 0, 0, 0, 0, &src, sub, Some(&area));
            self.context4.Signal(&pool.fence, fence_value).map_err(|e| format!("Fence::Signal: {e}"))?;
            self.context.Flush();
        }
        Ok(())
    }
}

pub struct DecodedReader {
    reader: IMFSourceReader,
    pub width: u32,
    pub height: u32,
    pub d3d11_aware: u32,
    primed: Option<(IMFSample, i64)>,
}

impl DecodedReader {
    pub fn next_sample(&mut self) -> Result<Option<(IMFSample, i64)>, String> {
        if let Some(first) = self.primed.take() {
            return Ok(Some(first));
        }
        // SAFETY : lecteur MF valide.
        unsafe { read_next_sample(&self.reader) }
    }
}

unsafe fn query_d3d11_aware(reader: &IMFSourceReader) -> u32 {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else {
        return 0;
    };
    let mut i = 0u32;
    loop {
        let mut cat = GUID::zeroed();
        let mut transform = None;
        // SAFETY : parcours des transformations du lecteur.
        if unsafe { ex.GetTransformForStream(FIRST_VIDEO, i, Some(&mut cat), &mut transform) }.is_err() {
            break;
        }
        if let Some(t) = transform
            && let Ok(attrs) = unsafe { t.GetAttributes() }
            && let Ok(v) = unsafe { attrs.GetUINT32(&MF_SA_D3D11_AWARE) }
            && v != 0
        {
            return v;
        }
        i += 1;
    }
    0
}

unsafe fn read_next_sample(reader: &IMFSourceReader) -> Result<Option<(IMFSample, i64)>, String> {
    for _ in 0..10_000 {
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample = None;
        // SAFETY : lecture synchrone d'un echantillon MF.
        unsafe {
            reader
                .ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))
                .map_err(|e| format!("ReadSample: {e}"))?;
        }
        if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            return Err("MF_SOURCE_READERF_ERROR".to_string());
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            return Ok(None);
        }
        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 && sample.is_none() {
            continue;
        }
        if let Some(s) = sample {
            return Ok(Some((s, ts)));
        }
    }
    Err("trop de trous consecutifs".to_string())
}
