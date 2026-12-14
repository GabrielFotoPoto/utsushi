//! Cote principal : D3D12 headless (aucune fenetre), importation des textures NV12 et fence partagees
//! depuis le fils (`DuplicateHandle` + `ID3D12Device::OpenSharedHandle`), attente de fence et readback GPU
//! du plan Y pour prouver la lecture effective et comparer l'empreinte de la 1re image.

use std::os::windows::io::{AsRawHandle, OwnedHandle};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_1;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

pub struct D3D12Parent {
    pub adapter_name: String,
    pub luid: u64,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    local_fence: ID3D12Fence,
    local_fence_val: u64,
    event: HANDLE,
}

impl Drop for D3D12Parent {
    fn drop(&mut self) {
        // SAFETY : evenement Win32 cree dans `D3D12Parent::new`.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

pub struct ImportedPool {
    pub textures: Vec<ID3D12Resource>,
    pub fence: ID3D12Fence,
}

impl D3D12Parent {
    pub fn new() -> Result<Self, String> {
        // SAFETY : initialisation DXGI + D3D12 headless (aucune fenetre, aucune swapchain).
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let mut chosen = None;
            let mut idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                let desc = adapter.GetDesc1().map_err(|e| format!("GetDesc1: {e}"))?;
                if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0 {
                    let name = String::from_utf16_lossy(
                        &desc.Description
                            [..desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len())],
                    );
                    let luid = ((desc.AdapterLuid.HighPart as u32 as u64) << 32) | u64::from(desc.AdapterLuid.LowPart);
                    chosen = Some((adapter, name, luid));
                    break;
                }
                idx += 1;
            }
            let (adapter, adapter_name, luid) = chosen.ok_or("aucun adaptateur GPU materiel trouve")?;

            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_1, &mut device)
                .map_err(|e| format!("D3D12CreateDevice: {e}"))?;
            let device = device.ok_or("ID3D12Device missing")?;

            let qdesc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            };
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&qdesc).map_err(|e| format!("CreateCommandQueue: {e}"))?;
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|e| format!("CreateCommandAllocator: {e}"))?;
            let local_fence: ID3D12Fence =
                device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| format!("CreateFence: {e}"))?;
            let event = CreateEventW(None, false, false, PCWSTR::null()).map_err(|e| format!("CreateEventW: {e}"))?;

            Ok(Self { adapter_name, luid, device, queue, allocator, local_fence, local_fence_val: 0, event })
        }
    }

    pub fn import_pool(
        &self,
        tex_handles: &[OwnedHandle],
        fence_handle: &OwnedHandle,
        width: u32,
        height: u32,
    ) -> Result<ImportedPool, String> {
        let mut textures = Vec::with_capacity(tex_handles.len());
        for (i, h) in tex_handles.iter().enumerate() {
            let res: ID3D12Resource =
                open_shared(&self.device, h).map_err(|e| format!("OpenSharedHandle texture[{i}]: {e}"))?;
            // SAFETY : lecture de la description reelle cote pilote (C16).
            let desc = unsafe { res.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || desc.Format != DXGI_FORMAT_NV12
                || desc.Width != u64::from(width)
                || desc.Height != height
            {
                return Err(format!(
                    "texture[{i}] desc inattendue: dim={:?} fmt={:?} {}x{}",
                    desc.Dimension, desc.Format, desc.Width, desc.Height
                ));
            }
            textures.push(res);
        }
        let fence: ID3D12Fence =
            open_shared(&self.device, fence_handle).map_err(|e| format!("OpenSharedHandle fence: {e}"))?;
        Ok(ImportedPool { textures, fence })
    }

    pub fn wait_fence(&self, fence: &ID3D12Fence, value: u64, timeout_ms: u32) -> Result<(), String> {
        // SAFETY : attente de fence partagee D3D12 via evenement Win32.
        unsafe {
            if fence.GetCompletedValue() >= value {
                return Ok(());
            }
            fence.SetEventOnCompletion(value, self.event).map_err(|e| format!("SetEventOnCompletion: {e}"))?;
            let res = WaitForSingleObject(self.event, timeout_ms);
            if res != WAIT_OBJECT_0 {
                return Err(format!("wait_fence timeout ({timeout_ms} ms) pour valeur {value}"));
            }
            Ok(())
        }
    }

    /// Copie le plan Y (subresource 0) de la texture NV12 partagee vers un buffer de readback D3D12
    /// et calcule l'empreinte FNV-1a 64 bits des octets lus.
    pub fn readback_y_hash(&mut self, pool: &ImportedPool, slot: usize) -> Result<u64, String> {
        let tex = pool.textures.get(slot).ok_or("slot hors bornes")?;
        // SAFETY : commandes D3D12 synchrones sur un readback buffer local, attendu par `local_fence`.
        unsafe {
            let tex_desc = tex.GetDesc();
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut num_rows = 0u32;
            let mut row_size = 0u64;
            let mut total_bytes = 0u64;
            self.device.GetCopyableFootprints(
                &tex_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut num_rows),
                Some(&mut row_size),
                Some(&mut total_bytes),
            );

            let heap_props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: total_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut readback: Option<ID3D12Resource> = None;
            self.device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .map_err(|e| format!("CreateCommittedResource readback: {e}"))?;
            let readback = readback.ok_or("readback buffer missing")?;

            self.allocator.Reset().map_err(|e| format!("allocator Reset: {e}"))?;
            let list: ID3D12GraphicsCommandList = self
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None)
                .map_err(|e| format!("CreateCommandList: {e}"))?;

            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(readback.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            // Liberer manuellement les clones dans `ManuallyDrop`.
            let _ = std::mem::ManuallyDrop::into_inner(dst.pResource);
            let _ = std::mem::ManuallyDrop::into_inner(src.pResource);

            list.Close().map_err(|e| format!("CommandList::Close: {e}"))?;
            let cmd_list: ID3D12CommandList = list.cast().map_err(|e| format!("cast CommandList: {e}"))?;
            self.queue.ExecuteCommandLists(&[Some(cmd_list)]);

            self.local_fence_val += 1;
            let val = self.local_fence_val;
            self.queue.Signal(&self.local_fence, val).map_err(|e| format!("queue Signal: {e}"))?;
            self.wait_fence(&self.local_fence, val, 5_000)?;

            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: total_bytes as usize };
            readback.Map(0, Some(&range), Some(&mut ptr)).map_err(|e| format!("readback Map: {e}"))?;
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), total_bytes as usize);
            let pitch = footprint.Footprint.RowPitch as usize;
            let row_bytes = row_size as usize;
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for r in 0..(num_rows as usize) {
                let start = r * pitch;
                let row = &bytes[start..start + row_bytes];
                for &b in row {
                    hash ^= u64::from(b);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            let empty_write = D3D12_RANGE { Begin: 0, End: 0 };
            readback.Unmap(0, Some(&empty_write));
            Ok(hash)
        }
    }
}

fn open_shared<T: Interface>(device: &ID3D12Device, handle: &OwnedHandle) -> windows::core::Result<T> {
    let mut out: Option<T> = None;
    // SAFETY : `handle` vit pendant l'appel ; `OpenSharedHandle` n'en prend pas possession.
    unsafe { device.OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut out)? };
    out.ok_or_else(windows::core::Error::empty)
}
