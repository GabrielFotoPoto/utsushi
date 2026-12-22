//! Le GPU du décodeur : périphérique D3D11 sur l'adaptateur demandé par son LUID (C12), gestionnaire de
//! périphérique de Media Foundation (décodage DXVA), pool de textures NV12 partageables et fence partagée.
//! Aucun `Map` : le processeur ne voit jamais un pixel (D2). Porté du spike S2 (`spikes/s2-gpu/src/decode.rs`).
//!
//! Les textures et la fence sont partagées par poignées NT : le principal les duplique depuis ce
//! processus (`DuplicateHandle`) ; elles restent ouvertes jusqu'à la fin du processus.

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_FENCE_FLAG_SHARED, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, IDXGIAdapter1, IDXGIFactory4, IDXGIResource1,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::Interface;

use crate::error::Fail;
use utsushi_ipc::limits::MAX_DIMENSION;
use utsushi_ipc::{ErrorCode, PixelFormat};

/// Verifie les dimensions, le pas de ligne (`row_pitch`) et la taille d'un tampon CPU NV12 avant
/// toute copie vers une texture D3D11 (derogation ciblee a D2, reservee a `Mpeg4s Decoder MFT`).
/// Retourne le nombre exact d'octets requis (`row_pitch * (height + height / 2)`).
pub fn validate_nv12_upload_layout(width: u32, height: u32, row_pitch: u32, buf_len: usize) -> Result<usize, Fail> {
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(Fail::new(ErrorCode::LimitExceeded, "nv12 upload dimensions > MAX_DIMENSION"));
    }
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(Fail::new(ErrorCode::CorruptMedia, "nv12 upload invalid dimensions"));
    }
    if row_pitch < width {
        return Err(Fail::new(ErrorCode::DecoderFailed, "nv12 upload row_pitch < width"));
    }
    let total_rows =
        height.checked_add(height / 2).ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "nv12 rows overflow"))?;
    let pitch_usize =
        usize::try_from(row_pitch).map_err(|_| Fail::new(ErrorCode::LimitExceeded, "nv12 pitch overflow"))?;
    let rows_usize =
        usize::try_from(total_rows).map_err(|_| Fail::new(ErrorCode::LimitExceeded, "nv12 rows usize overflow"))?;
    let required =
        pitch_usize.checked_mul(rows_usize).ok_or_else(|| Fail::new(ErrorCode::LimitExceeded, "nv12 size overflow"))?;
    if buf_len < required {
        return Err(Fail::new(ErrorCode::DecoderFailed, "nv12 buffer shorter than layout"));
    }
    Ok(required)
}

/// Convertit le format de pixels IPC en format DXGI du pool partagé.
fn dxgi_format_for(pixel_format: PixelFormat) -> Result<DXGI_FORMAT, Fail> {
    match pixel_format {
        PixelFormat::Nv12 => Ok(DXGI_FORMAT_NV12),
        PixelFormat::P010 => Ok(DXGI_FORMAT_P010),
        PixelFormat::Unknown => Err(Fail::new(ErrorCode::UnsupportedProfile, "unknown pool pixel format")),
    }
}

/// Rectangle de l'image décodée à copier (zone affichée, rognage exclu), en pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Une poignée NT partagée, fermée avec le pool.
#[derive(Debug)]
struct SharedHandle(HANDLE);

impl SharedHandle {
    fn value(&self) -> u64 {
        self.0.0 as usize as u64
    }
}

impl Drop for SharedHandle {
    fn drop(&mut self) {
        // SAFETY : la poignée vient de `CreateSharedHandle`, nous appartient et n'est fermée qu'ici.
        unsafe { CloseHandle(self.0).ok() };
    }
}

/// Pool de textures partageables (NV12 ou P010) et fence partagée.
pub struct Pool {
    textures: Vec<ID3D11Texture2D>,
    handles: Vec<SharedHandle>,
    fence: ID3D11Fence,
    fence_handle: SharedHandle,
    pub width: u32,
    pub height: u32,
    pub pixel_format: PixelFormat,
}

impl Pool {
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    /// Valeurs, dans ce processus, des poignées des textures (une par emplacement) : à annoncer au principal.
    pub fn handle_values(&self) -> Vec<u64> {
        self.handles.iter().map(SharedHandle::value).collect()
    }

    pub fn fence_handle_value(&self) -> u64 {
        self.fence_handle.value()
    }

    /// Attend que le GPU ait atteint `value` sur la fence du pool (sans créer de poignée système).
    pub fn wait_fence(&self, value: u64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // SAFETY : `GetCompletedValue` est lecture seule et thread-safe sur `ID3D11Fence`.
        while unsafe { self.fence.GetCompletedValue() } < value && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
    }
}

pub struct Gpu {
    luid: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    context4: ID3D11DeviceContext4,
    manager: IMFDXGIDeviceManager,
}

impl Gpu {
    /// Ouvre l'adaptateur de LUID `luid` ; refus (`GpuMismatch`) s'il n'existe pas sur ce poste.
    /// Media Foundation doit être démarré (voir [`crate::Runtime`]).
    pub fn new(luid: u64) -> Result<Gpu, Fail> {
        // SAFETY : COM / D3D11 / Media Foundation. Chaque pointeur brut vient d'un appel qui vient de réussir
        // et ne survit pas à l'objet qui le possède ; les sorties sont des variables locales.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| Fail::gpu("dxgi factory", &e))?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 })
                .map_err(|e| Fail { code: ErrorCode::GpuMismatch, at: "adapter by luid", hresult: Some(e.code().0) })?;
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
            .map_err(|e| Fail::gpu("d3d11 device", &e))?;
            let missing = || Fail::new(ErrorCode::GpuSharingUnsupported, "d3d11 device missing");
            let (device, context) = (device.ok_or_else(missing)?, context.ok_or_else(missing)?);
            // Media Foundation utilise ce périphérique depuis ses propres fils : protection obligatoire.
            let multithread: ID3D11Multithread = device.cast().map_err(|e| Fail::gpu("multithread", &e))?;
            let _ = multithread.SetMultithreadProtected(true);
            let context4: ID3D11DeviceContext4 = context.cast().map_err(|e| Fail::gpu("context4", &e))?;

            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(|e| Fail::gpu("dxgi manager", &e))?;
            let manager = manager.ok_or_else(|| Fail::new(ErrorCode::GpuSharingUnsupported, "dxgi manager missing"))?;
            manager.ResetDevice(&device, token).map_err(|e| Fail::gpu("reset device", &e))?;

            Ok(Gpu { luid, device, context, context4, manager })
        }
    }

    pub fn luid(&self) -> u64 {
        self.luid
    }

    /// Le gestionnaire est tenu vivant par le `Gpu` (le lecteur n'en garde qu'une référence).
    pub fn device_manager(&self) -> &IMFDXGIDeviceManager {
        &self.manager
    }

    /// Soumet les commandes en attente et libère les destructions différées du contexte D3D11.
    pub fn flush(&self) {
        // SAFETY : le contexte est protégé pour plusieurs fils (`SetMultithreadProtected`).
        unsafe {
            self.context.Flush();
        }
    }

    /// Crée `slots` textures NV12 de `width` x `height` partageables en lecture seule, et la fence.
    pub fn create_pool(&self, width: u32, height: u32, slots: usize) -> Result<Pool, Fail> {
        self.create_pool_with_format(width, height, slots, PixelFormat::Nv12)
    }

    /// Crée `slots` textures `pixel_format` (NV12 ou P010) de `width` x `height` partageables en lecture seule, et la fence.
    pub fn create_pool_with_format(
        &self,
        width: u32,
        height: u32,
        slots: usize,
        pixel_format: PixelFormat,
    ) -> Result<Pool, Fail> {
        let format = dxgi_format_for(pixel_format)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        let (mut textures, mut handles) = (Vec::with_capacity(slots), Vec::with_capacity(slots));
        // SAFETY : COM ; `desc` et les sorties sont locales ; la poignée créée est prise aussitôt par `SharedHandle`.
        unsafe {
            for _ in 0..slots {
                let mut texture = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .map_err(|e| Fail::gpu("create texture", &e))?;
                let texture = texture.ok_or_else(|| Fail::new(ErrorCode::GpuSharingUnsupported, "texture missing"))?;
                let resource: IDXGIResource1 = texture.cast().map_err(|e| Fail::gpu("texture resource", &e))?;
                // Moindre privilège : le principal ne fait que lire la texture.
                let handle = resource
                    .CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)
                    .map_err(|e| Fail::gpu("texture shared handle", &e))?;
                handles.push(SharedHandle(handle));
                textures.push(texture);
            }
            let device5: ID3D11Device5 = self.device.cast().map_err(|e| Fail::gpu("device5", &e))?;
            let mut fence: Option<ID3D11Fence> = None;
            device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence).map_err(|e| Fail::gpu("create fence", &e))?;
            let fence = fence.ok_or_else(|| Fail::new(ErrorCode::GpuSharingUnsupported, "fence missing"))?;
            // GENERIC_ALL comme au spike S2 (la fence est ouverte par D3D12) ; à resserrer avec 1.6.
            let fence_handle = fence
                .CreateSharedHandle(None, GENERIC_ALL.0, None)
                .map_err(|e| Fail::gpu("fence shared handle", &e))?;
            Ok(Pool { textures, handles, fence, fence_handle: SharedHandle(fence_handle), width, height, pixel_format })
        }
    }

    /// Copie, **sur le GPU**, la zone `region` de la sous-ressource `subresource` de `source` vers l'emplacement
    /// `slot`, puis signale `fence_value` quand la copie est finie.
    pub fn copy_and_signal(
        &self,
        pool: &Pool,
        slot: usize,
        source: &ID3D11Texture2D,
        subresource: u32,
        region: Region,
        fence_value: u64,
    ) -> Result<(), Fail> {
        let target = pool.textures.get(slot).ok_or_else(|| Fail::new(ErrorCode::Internal, "slot out of pool"))?;
        let area = D3D11_BOX {
            left: region.x,
            top: region.y,
            front: 0,
            right: region.x + region.width,
            bottom: region.y + region.height,
            back: 1,
        };
        // SAFETY : COM ; les textures vivent pendant l'appel, `area` est locale et a été bornée par l'appelant
        // à la description de `source`. Le contexte est protégé pour plusieurs fils (`SetMultithreadProtected`).
        unsafe {
            self.context.CopySubresourceRegion(target, 0, 0, 0, 0, source, subresource, Some(&area));
            self.context4.Signal(&pool.fence, fence_value).map_err(|e| Fail::gpu("fence signal", &e))?;
            self.context.Flush();
        }
        Ok(())
    }

    /// Charge un tampon CPU NV12 vers l'emplacement `slot` du pool partage D3D11 puis signale `fence_value`.
    /// Derogation ciblee a D2 (accord utilisateur 2026-12-21), reservee exclusivement a `Mpeg4s Decoder MFT`
    /// (`Codec::Mpeg4Part2`, MFT logicielle `MF_SA_D3D11_AWARE = 0`). Tailles et pas de ligne verifies avant copie.
    pub fn upload_nv12_and_signal(
        &self,
        pool: &Pool,
        slot: usize,
        cpu_nv12: &[u8],
        row_pitch: u32,
        fence_value: u64,
    ) -> Result<(), Fail> {
        if pool.pixel_format != PixelFormat::Nv12 {
            return Err(Fail::new(ErrorCode::UnsupportedProfile, "cpu upload requires nv12 pool"));
        }
        let _required = validate_nv12_upload_layout(pool.width, pool.height, row_pitch, cpu_nv12.len())?;
        let target = pool.textures.get(slot).ok_or_else(|| Fail::new(ErrorCode::Internal, "slot out of pool"))?;
        // SAFETY : `validate_nv12_upload_layout` garantit que `cpu_nv12` couvre au moins
        // `row_pitch * (pool.height + pool.height / 2)` octets et que `row_pitch >= pool.width` sur une
        // texture `DXGI_FORMAT_NV12` `D3D11_USAGE_DEFAULT` ; le contexte est protege `SetMultithreadProtected`.
        unsafe {
            self.context.UpdateSubresource(target, 0, None, cpu_nv12.as_ptr().cast(), row_pitch, 0);
            self.context4.Signal(&pool.fence, fence_value).map_err(|e| Fail::gpu("fence signal", &e))?;
            self.context.Flush();
        }
        Ok(())
    }
}
