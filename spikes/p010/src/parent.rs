//! Processus parent :
//! - Enumere les GPU materiels DX12 (RTX 5070 Ti + Radeon integree)
//! - Verifie Features::TEXTURE_FORMAT_P010 et TEXTURE_FORMAT_16BIT_NORM dans wgpu 30.0.2
//! - Mesure GetResourceAllocationInfo (D3D12) pour P010 en 1080p et 4K
//! - Lance le fils confine AppContainer sur le meme LUID, importe le pool P010 (DXGI_SHARED_RESOURCE_READ)
//! - Rend l'image P010 via R16Unorm/Rg16Unorm + shader 65535/65472 et verifie les 8 couleurs de reference (+ bord droit x=1915) a +-2 niveaux.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use wgpu::hal::api::Dx12;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_DATA_FORMAT_INFO, D3D12_FEATURE_FORMAT_INFO, D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    ID3D12Device, ID3D12Fence, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

use crate::launch::{
    AppContainerSid, Job, LaunchMode, SHARED_FENCE_READ, SHARED_TEXTURE_READ, delete_profile,
    duplicate_file_read_only, import_child_handle, launch_child, profile_ac_dir,
};

const PROFILE_NAME: &str = "utsushi.spike.p010";
const GENERIC_ALL: u32 = 0x1000_0000;

/// Couleurs attendues au centre des 8 bandes verticales de 1916x1080 (+ bord droit x=1915).
const REF_SAMPLES: &[(u32, &str, [u8; 3])] = &[
    (120, "rouge", [220, 40, 40]),
    (359, "vert", [40, 210, 40]),
    (598, "bleu", [40, 40, 220]),
    (837, "jaune", [220, 220, 40]),
    (1076, "cyan", [40, 210, 210]),
    (1315, "magenta", [210, 40, 210]),
    (1554, "gris", [128, 128, 128]),
    (1793, "clair", [235, 235, 235]),
    (1915, "bord_1915", [235, 235, 235]),
];

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::task::Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park();
    }
}

fn luid_of(adapter: &wgpu::Adapter) -> Result<u64, String> {
    let desc = unsafe {
        adapter
            .as_hal::<Dx12>()
            .ok_or("pas d'adaptateur DX12")?
            .raw_adapter()
            .GetDesc()
            .map_err(|e| format!("GetDesc: {e}"))?
    };
    Ok((u64::from(desc.AdapterLuid.HighPart as u32) << 32) | u64::from(desc.AdapterLuid.LowPart))
}

fn d3d12_p010_pool_vram_delta(
    device: &ID3D12Device,
    luid: u64,
    width: u64,
    height: u32,
    slots: usize,
) -> (u64, u64) {
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else {
            return (0, 0);
        };
        let dxgi_luid = windows::Win32::Foundation::LUID {
            LowPart: (luid & 0xFFFF_FFFF) as u32,
            HighPart: (luid >> 32) as i32,
        };
        let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter3>(dxgi_luid) else {
            return (0, 0);
        };
        let query = || -> (u64, u64) {
            let mut loc = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut loc);
            let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non);
            (loc.CurrentUsage, non.CurrentUsage)
        };
        let (loc0, non0) = query();
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_P010,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let mut held = Vec::with_capacity(slots);
        for _ in 0..slots {
            let mut tex: Option<ID3D12Resource> = None;
            if device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_SHARED,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )
                .is_ok()
                && let Some(t) = tex
            {
                held.push(t);
            }
        }
        let (loc1, non1) = query();
        drop(held);
        (loc1.saturating_sub(loc0), non1.saturating_sub(non0))
    }
}

fn d3d12_p010_alloc_bytes(device: &ID3D12Device, width: u64, height: u32) -> (u64, u64) {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width,
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_P010,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
        ..Default::default()
    };
    let info = unsafe { device.GetResourceAllocationInfo(0, &[desc]) };
    (info.SizeInBytes, info.Alignment)
}

fn probe_d3d12_p010_nt_sharing(device: &ID3D12Device) -> Result<(), String> {
    unsafe {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_P010,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            ..Default::default()
        };
        let mut tex: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut tex,
            )
            .map_err(|e| format!("CreateCommittedResource P010 (HRESULT=0x{:08X}: {e})", e.code().0 as u32))?;
        let tex = tex.ok_or("CreateCommittedResource P010: None")?;
        let h = device
            .CreateSharedHandle(&tex, None, GENERIC_ALL, PCWSTR::null())
            .map_err(|e| format!("CreateSharedHandle P010 (HRESULT=0x{:08X}: {e})", e.code().0 as u32))?;
        drop(OwnedHandle::from_raw_handle(h.0));

        let fence: ID3D12Fence = device
            .CreateFence(0, D3D12_FENCE_FLAG_SHARED)
            .map_err(|e| format!("CreateFence (HRESULT=0x{:08X}: {e})", e.code().0 as u32))?;
        let fh = device
            .CreateSharedHandle(&fence, None, GENERIC_ALL, PCWSTR::null())
            .map_err(|e| format!("CreateSharedHandle fence (HRESULT=0x{:08X}: {e})", e.code().0 as u32))?;
        drop(OwnedHandle::from_raw_handle(fh.0));
        Ok(())
    }
}

fn open_shared<T: Interface>(device: &ID3D12Device, handle: &OwnedHandle) -> Result<T, String> {
    let mut out: Option<T> = None;
    unsafe {
        device
            .OpenSharedHandle(HANDLE(handle.as_raw_handle()), &mut out)
            .map_err(|e| format!("OpenSharedHandle (HRESULT=0x{:08X}: {e})", e.code().0 as u32))?;
    }
    out.ok_or_else(|| "OpenSharedHandle: None".into())
}

fn wait_fence(fence: &ID3D12Fence, value: u64) -> Result<(), String> {
    unsafe {
        if fence.GetCompletedValue() >= value {
            return Ok(());
        }
        let ev = CreateEventW(None, false, false, PCWSTR::null()).map_err(|e| format!("CreateEventW: {e}"))?;
        let owned = OwnedHandle::from_raw_handle(ev.0);
        fence
            .SetEventOnCompletion(value, HANDLE(owned.as_raw_handle()))
            .map_err(|e| format!("SetEventOnCompletion: {e}"))?;
        let w = WaitForSingleObject(HANDLE(owned.as_raw_handle()), 5_000);
        if w != WAIT_OBJECT_0 {
            return Err(format!("WaitForSingleObject: {}", w.0));
        }
        Ok(())
    }
}

fn parse_kv(line: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for tok in line.split_whitespace().skip(1) {
        if let Some((k, v)) = tok.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

fn render_and_check(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<(u8, String), String> {
    let y_view = tex.create_view(&wgpu::TextureViewDescriptor {
        label: Some("p010-y"),
        aspect: wgpu::TextureAspect::Plane0,
        format: Some(wgpu::TextureFormat::R16Unorm),
        ..Default::default()
    });
    let uv_view = tex.create_view(&wgpu::TextureViewDescriptor {
        label: Some("p010-uv"),
        aspect: wgpu::TextureAspect::Plane1,
        format: Some(wgpu::TextureFormat::Rg16Unorm),
        ..Default::default()
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("p010-sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    // BT.709 : Kr = 0.2126, Kb = 0.0722, full = 0.0 (plage limitee)
    let params_data: [f32; 4] = [0.2126, 0.0722, 0.0, 0.0];
    let params_bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(params_data.as_ptr().cast::<u8>(), std::mem::size_of_val(&params_data))
    };
    let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("p010-params"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&params_buf, 0, params_bytes);

    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("p010-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });

    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("p010-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&y_view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&uv_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: params_buf.as_entire_binding() },
        ],
    });

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("p010-shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("p010.wgsl").into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("p010-pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("p010-rp"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("p010-rt"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&Default::default());

    let unpadded_bpr = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bpr = unpadded_bpr.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("p010-readback"),
        size: u64::from(padded_bpr) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("p010-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(&pipeline);
        rp.set_bind_group(0, &bg, &[]);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bpr),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv()
        .map_err(|_| "map_async channel closed".to_string())?
        .map_err(|e| format!("map_async: {e}"))?;

    let data = slice.get_mapped_range().map_err(|e| format!("get_mapped_range: {e}"))?;
    let y = height / 2;
    let mut max_diff = 0u8;
    let mut details = Vec::new();
    for &(x, name, exp) in REF_SAMPLES {
        let x = x.min(width - 1);
        let off = (y * padded_bpr + x * 4) as usize;
        let got = [data[off], data[off + 1], data[off + 2]];
        let d = got[0]
            .abs_diff(exp[0])
            .max(got[1].abs_diff(exp[1]))
            .max(got[2].abs_diff(exp[2]));
        max_diff = max_diff.max(d);
        details.push(format!("{name}=({},{},{})/exp({},{},{})[d={d}]", got[0], got[1], got[2], exp[0], exp[1], exp[2]));
    }
    drop(data);
    readback.unmap();
    Ok((max_diff, details.join(" ")))
}

fn test_adapter(adapter: &wgpu::Adapter, exe: &Path, sample_path: &Path, sid: &AppContainerSid, ac_dir: &Path) -> Result<(), String> {
    let info = adapter.get_info();
    let luid = luid_of(adapter)?;
    println!("=== GPU: {} ({:?}, vendor=0x{:04X}, device=0x{:04X}, luid=0x{:016X}) ===", info.name, info.device_type, info.vendor, info.device, luid);

    let feats = adapter.features();
    let has_p010 = feats.contains(wgpu::Features::TEXTURE_FORMAT_P010);
    let has_16norm = feats.contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    let has_nv12 = feats.contains(wgpu::Features::TEXTURE_FORMAT_NV12);
    println!("  wgpu features: P010={has_p010}, 16BIT_NORM={has_16norm}, NV12={has_nv12}");
    if !has_p010 || !has_16norm {
        return Err(format!("features wgpu manquantes (P010={has_p010}, 16BIT_NORM={has_16norm})"));
    }

    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("spike-p010"),
        required_features: wgpu::Features::TEXTURE_FORMAT_P010
            | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM
            | wgpu::Features::TEXTURE_FORMAT_NV12,
        ..Default::default()
    }))
    .map_err(|e| format!("request_device: {e}"))?;

    let uncaptured: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let u_clone = Arc::clone(&uncaptured);
    device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
        if let Ok(mut g) = u_clone.lock() {
            g.get_or_insert_with(|| e.to_string());
        }
    }));

    // Sonde D3D12 P010 + tailles GetResourceAllocationInfo et delta VRAM (1080p et 4K).
    let (alloc_1080, alloc_4k, vram_d12_1080, vram_d12_4k, probe_res) = unsafe {
        let hal = device.as_hal::<Dx12>().ok_or("pas de hal DX12")?;
        let raw = hal.raw_device();
        let a1080 = d3d12_p010_alloc_bytes(raw, 1920, 1080);
        let a4k = d3d12_p010_alloc_bytes(raw, 3840, 2160);
        let v1080 = d3d12_p010_pool_vram_delta(raw, luid, 1920, 1080, 3);
        let v4k = d3d12_p010_pool_vram_delta(raw, luid, 3840, 2160, 3);
        let probe = probe_d3d12_p010_nt_sharing(raw);
        (a1080, a4k, v1080, v4k, probe)
    };
    println!(
        "  D3D12 probe P010 NT sharing: {:?}",
        probe_res.as_ref().map(|_| "OK")
    );
    println!(
        "  D3D12 GetResourceAllocationInfo P010: 1080p={} o (x3={:.2} Mo, align={}), 4K={} o (x3={:.2} Mo, align={})",
        alloc_1080.0,
        (alloc_1080.0 * 3) as f64 / (1024.0 * 1024.0),
        alloc_1080.1,
        alloc_4k.0,
        (alloc_4k.0 * 3) as f64 / (1024.0 * 1024.0),
        alloc_4k.1,
    );
    println!(
        "  D3D12 QueryVideoMemoryInfo delta (3 slots P010): 1080p local={:.2} Mo non_local={:.2} Mo | 4K local={:.2} Mo non_local={:.2} Mo",
        vram_d12_1080.0 as f64 / (1024.0 * 1024.0),
        vram_d12_1080.1 as f64 / (1024.0 * 1024.0),
        vram_d12_4k.0 as f64 / (1024.0 * 1024.0),
        vram_d12_4k.1 as f64 / (1024.0 * 1024.0),
    );

    // Lancement du fils confine AppContainer.
    let job = Job::new().map_err(|e| format!("Job::new: {e}"))?;
    let args = vec!["child".to_string(), "--luid".to_string(), format!("{luid:x}")];
    let mut launched = launch_child(
        &job,
        exe,
        &args,
        ac_dir,
        LaunchMode::AppContainer { sid, ac_dir },
    )
    .map_err(|e| format!("launch_child AppContainer: {e}"))?;

    let mut reader = BufReader::new(launched.from_child.try_clone().map_err(|e| format!("clone pipe: {e}"))?);
    let mut hello = String::new();
    reader.read_line(&mut hello).map_err(|e| format!("lecture HELLO: {e}"))?;
    if hello.trim() != "HELLO" {
        return Err(format!("HELLO inattendu: {hello:?}"));
    }

    let sample_file = File::open(sample_path).map_err(|e| format!("ouverture sample: {e}"))?;
    let dup_file = duplicate_file_read_only(&sample_file, &launched.process)
        .map_err(|e| format!("duplicate_file_read_only: {e}"))?;

    writeln!(launched.to_child, "RUN {dup_file}").map_err(|e| format!("ecriture RUN: {e}"))?;
    launched.to_child.flush().map_err(|e| format!("flush RUN: {e}"))?;

    let mut reply = String::new();
    reader.read_line(&mut reply).map_err(|e| format!("lecture reponse RUN: {e}"))?;
    let reply = reply.trim();
    if !reply.starts_with("OK ") {
        let _ = writeln!(launched.to_child, "QUIT");
        let _ = launched.to_child.flush();
        let _ = launched.wait_or_kill(3_000);
        return Err(format!("fils AppContainer: {reply}"));
    }

    let kv = parse_kv(reply);
    println!("  Fils AppContainer MFT: mft={} fmt={} coded={} out_mt={} ap={} copy={}x{}",
        kv.get("mft").map(String::as_str).unwrap_or("?"),
        kv.get("fmt").map(String::as_str).unwrap_or("?"),
        kv.get("coded").map(String::as_str).unwrap_or("?"),
        kv.get("out_mt").map(String::as_str).unwrap_or("?"),
        kv.get("ap").map(String::as_str).unwrap_or("?"),
        kv.get("w").map(String::as_str).unwrap_or("?"),
        kv.get("h").map(String::as_str).unwrap_or("?"),
    );
    println!("  Sorties MFT: init=[{}] post_change=[{}] chosen={}",
        kv.get("init").map(String::as_str).unwrap_or("?"),
        kv.get("post").map(String::as_str).unwrap_or("?"),
        kv.get("chosen").map(String::as_str).unwrap_or("?"),
    );
    let vram1080: u64 = kv.get("vram1080").and_then(|s| s.parse().ok()).unwrap_or(0);
    let vram4k: u64 = kv.get("vram4k").and_then(|s| s.parse().ok()).unwrap_or(0);
    println!(
        "  D3D11 QueryVideoMemoryInfo delta (3 slots P010): 1080p={:.2} Mo ({} o), 4K={:.2} Mo ({} o)",
        vram1080 as f64 / (1024.0 * 1024.0),
        vram1080,
        vram4k as f64 / (1024.0 * 1024.0),
        vram4k,
    );

    let width: u32 = kv.get("w").and_then(|s| s.parse().ok()).ok_or("w manquant")?;
    let height: u32 = kv.get("h").and_then(|s| s.parse().ok()).ok_or("h manquant")?;
    let h0: u64 = kv.get("h0").and_then(|s| s.parse().ok()).ok_or("h0 manquant")?;
    let h1: u64 = kv.get("h1").and_then(|s| s.parse().ok()).ok_or("h1 manquant")?;
    let h2: u64 = kv.get("h2").and_then(|s| s.parse().ok()).ok_or("h2 manquant")?;
    let hf: u64 = kv.get("hf").and_then(|s| s.parse().ok()).ok_or("hf manquant")?;

    // Importation dans le processus principal (D3D12 + wgpu).
    let (slot0_tex, plane_count, imported_fmt) = unsafe {
        let hal = device.as_hal::<Dx12>().ok_or("pas de hal DX12")?;
        let raw = hal.raw_device();

        let fh_dup = import_child_handle(&launched.process, hf, SHARED_FENCE_READ)
            .map_err(|e| format!("DuplicateHandle fence: {e}"))?;
        let fence: ID3D12Fence = open_shared(raw, &fh_dup)?;
        wait_fence(&fence, 1)?;

        let mut slot0_res: Option<ID3D12Resource> = None;
        let mut planes = 0u8;
        let mut fmt_code = 0i32;
        for (idx, h_raw) in [h0, h1, h2].into_iter().enumerate() {
            let dup = import_child_handle(&launched.process, h_raw, SHARED_TEXTURE_READ)
                .map_err(|e| format!("DuplicateHandle tex slot {idx}: {e}"))?;
            let res: ID3D12Resource = open_shared(raw, &dup)?;
            let d = res.GetDesc();
            if d.Format != DXGI_FORMAT_P010 || d.Width != u64::from(width) || d.Height != height {
                return Err(format!(
                    "slot {idx} desc inattendue: fmt={} {}x{} (attendu P010 {}x{})",
                    d.Format.0, d.Width, d.Height, width, height
                ));
            }
            if idx == 0 {
                let mut finfo = D3D12_FEATURE_DATA_FORMAT_INFO { Format: d.Format, PlaneCount: 0 };
                let _ = raw.CheckFeatureSupport(
                    D3D12_FEATURE_FORMAT_INFO,
                    std::ptr::from_mut(&mut finfo).cast(),
                    size_of::<D3D12_FEATURE_DATA_FORMAT_INFO>() as u32,
                );
                planes = finfo.PlaneCount;
                fmt_code = d.Format.0;
                slot0_res = Some(res);
            }
        }
        let tex_desc = wgpu::TextureDescriptor {
            label: Some("pool-p010-slot0"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::P010,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let hal_tex = wgpu::hal::dx12::Device::texture_from_raw(
            slot0_res.ok_or("slot0 None")?,
            tex_desc.format,
            tex_desc.dimension,
            tex_desc.size,
            tex_desc.mip_level_count,
            tex_desc.sample_count,
        );
        let wgpu_tex = device.create_texture_from_hal::<Dx12>(hal_tex, &tex_desc, wgpu::wgt::TextureUses::UNINITIALIZED);
        (wgpu_tex, planes, fmt_code)
    };
    println!("  Import D3D12 3 slots P010 (DXGI_SHARED_RESOURCE_READ): OK (fmt={imported_fmt}, planes={plane_count})");

    let (max_diff, details) = render_and_check(&device, &queue, &slot0_tex, width, height)?;
    if let Some(err) = uncaptured.lock().ok().and_then(|mut g| g.take()) {
        return Err(format!("wgpu uncaptured error: {err}"));
    }
    println!("  Rendu wgpu R16Unorm/Rg16Unorm (65535/65472): max_diff={max_diff}/255 (seuil <=2)");
    println!("  Couleurs: {details}");

    let _ = writeln!(launched.to_child, "QUIT");
    let _ = launched.to_child.flush();
    let _ = launched.wait_or_kill(3_000);

    if max_diff > 2 {
        return Err(format!("ecart couleur trop eleve: max_diff={max_diff} > 2"));
    }
    Ok(())
}

pub fn run_parent(args: &[String]) -> Result<bool, String> {
    let sample_path = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("utsushi_spike_p010.h265"));
    if !sample_path.exists() {
        return Err(format!("echantillon introuvable: {}", sample_path.display()));
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;

    let (sid, created) = AppContainerSid::ensure(PROFILE_NAME).map_err(|e| format!("AppContainerSid: {e}"))?;
    let ac_dir = profile_ac_dir(PROFILE_NAME).map_err(|e| format!("profile_ac_dir: {e}"))?;
    let _ = std::fs::create_dir_all(&ac_dir);

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapters: Vec<wgpu::Adapter> = block_on(instance.enumerate_adapters(wgpu::Backends::DX12))
        .into_iter()
        .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
        .collect();

    println!("Adaptateurs DX12 materiels detectes: {}", adapters.len());
    let mut all_ok = !adapters.is_empty();
    for adapter in &adapters {
        match test_adapter(adapter, &exe, &sample_path, &sid, &ac_dir) {
            Ok(()) => println!("  => VERDICT GPU: OK"),
            Err(e) => {
                println!("  => VERDICT GPU: ECHEC ({e})");
                all_ok = false;
            }
        }
    }

    drop(sid);
    if created {
        let _ = delete_profile(PROFILE_NAME);
    }
    Ok(all_ok)
}
