//! Processus fils confine AppContainer :
//! - Ouvre D3D11 sur le LUID impose par le parent
//! - Mesure la memoire GPU locale d'un pool P010 (3 slots) en 1080p et 4K
//! - Ouvre la MFT HEVC en mode DXVA D3D11, verifie P010 en sortie sur un flux Main 10 1916x1080
//! - Copie la 1re image P010 (zone 1916x1080) dans un pool P010 partage (DXGI_SHARED_RESOURCE_READ) et signale la fence.

use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::process::ExitCode;

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_FENCE_FLAG_SHARED,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, DXGI_SHARED_RESOURCE_READ,
    IDXGIAdapter3, IDXGIFactory4, IDXGIResource1,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFShutdown, MFStartup,
    MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_HEVC,
    MFVideoFormat_IYUV, MFVideoFormat_NV12, MFVideoFormat_P010, MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows::core::{GUID, Interface};

pub const POOL_SLOTS: usize = 3;

struct SharedHandle(HANDLE);
impl Drop for SharedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct P010Pool {
    textures: Vec<ID3D11Texture2D>,
    handles: Vec<SharedHandle>,
    fence: ID3D11Fence,
    fence_handle: SharedHandle,
}

fn fmt_err(step: &str, e: &windows::core::Error) -> String {
    format!("{step} (HRESULT=0x{:08X}: {e})", e.code().0 as u32)
}

fn subtype_name(g: GUID) -> String {
    if g == MFVideoFormat_P010 {
        "P010".into()
    } else if g == MFVideoFormat_NV12 {
        "NV12".into()
    } else if g == MFVideoFormat_YUY2 {
        "YUY2".into()
    } else if g == MFVideoFormat_IYUV {
        "IYUV".into()
    } else {
        let fourcc = g.data1.to_le_bytes();
        if fourcc.iter().all(|b| b.is_ascii_graphic()) {
            format!("FOURCC({})", String::from_utf8_lossy(&fourcc))
        } else {
            format!("{g:?}")
        }
    }
}

fn query_vram(adapter: &IDXGIAdapter3) -> u64 {
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    if unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.is_ok() {
        info.CurrentUsage
    } else {
        0
    }
}

fn create_p010_pool(device: &ID3D11Device, width: u32, height: u32, slots: usize) -> Result<P010Pool, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_P010,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
    };
    let mut textures = Vec::with_capacity(slots);
    let mut handles = Vec::with_capacity(slots);
    unsafe {
        for i in 0..slots {
            let mut tex = None;
            device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| fmt_err(&format!("CreateTexture2D P010 slot {i}"), &e))?;
            let tex = tex.ok_or_else(|| "CreateTexture2D P010: None".to_string())?;
            let res: IDXGIResource1 = tex.cast().map_err(|e| fmt_err("cast IDXGIResource1", &e))?;
            let h = res
                .CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)
                .map_err(|e| fmt_err(&format!("CreateSharedHandle P010 slot {i}"), &e))?;
            handles.push(SharedHandle(h));
            textures.push(tex);
        }
        let dev5: ID3D11Device5 = device.cast().map_err(|e| fmt_err("cast ID3D11Device5", &e))?;
        let mut fence: Option<ID3D11Fence> = None;
        dev5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)
            .map_err(|e| fmt_err("CreateFence", &e))?;
        let fence = fence.ok_or_else(|| "CreateFence: None".to_string())?;
        let fh = fence
            .CreateSharedHandle(None, GENERIC_ALL.0, None)
            .map_err(|e| fmt_err("CreateSharedHandle fence", &e))?;
        Ok(P010Pool { textures, handles, fence, fence_handle: SharedHandle(fh) })
    }
}

/// Decoupe un flux HEVC Annex B en unites d'acces (VPS/SPS/PPS + tranche).
fn split_hevc_access_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 4 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut aus = Vec::new();
    let mut au_start: Option<usize> = None;
    let mut has_vcl = false;
    for &(sc_pos, nal_pos) in &starts {
        if nal_pos >= data.len() {
            continue;
        }
        let nal_type = (data[nal_pos] >> 1) & 0x3F;
        let is_vcl = nal_type <= 31;
        let starts_new_au = if let Some(_) = au_start {
            if has_vcl {
                if !is_vcl {
                    // Debut d'un nouveau jeu de parametres ou AUD apres une tranche VCL
                    matches!(nal_type, 32 | 33 | 34 | 35)
                } else {
                    // Premiere tranche d'une nouvelle image (first_slice_segment_in_pic_flag = bit 7 de nal_pos+2)
                    nal_pos + 2 < data.len() && (data[nal_pos + 2] & 0x80) != 0
                }
            } else {
                false
            }
        } else {
            false
        };
        if starts_new_au {
            if let Some(s) = au_start {
                aus.push(&data[s..sc_pos]);
            }
            au_start = Some(sc_pos);
            has_vcl = is_vcl;
        } else {
            if au_start.is_none() {
                au_start = Some(sc_pos);
            }
            if is_vcl {
                has_vcl = true;
            }
        }
    }
    if let Some(s) = au_start {
        aus.push(&data[s..]);
    }
    aus
}

unsafe fn list_and_select_output(mft: &IMFTransform, prefer_p010: bool) -> Result<(Vec<String>, String, u32, u32, Option<(u32, u32)>), String> {
    let mut subtypes = Vec::new();
    let mut chosen: Option<(IMFMediaType, String)> = None;
    let mut fallback: Option<(IMFMediaType, String)> = None;
    let mut idx = 0u32;
    loop {
        let mt = match unsafe { mft.GetOutputAvailableType(0, idx) } {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = unsafe { mt.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() };
        let name = subtype_name(sub);
        subtypes.push(name.clone());
        if prefer_p010 && sub == MFVideoFormat_P010 && chosen.is_none() {
            chosen = Some((mt, name));
        } else if sub == MFVideoFormat_NV12 && fallback.is_none() {
            fallback = Some((mt, name));
        }
        idx += 1;
    }
    let (mt, chosen_name) = chosen.or(fallback).ok_or_else(|| {
        format!("aucun type de sortie P010/NV12 (disponibles: {})", subtypes.join(","))
    })?;
    unsafe {
        mft.SetOutputType(0, &mt, 0)
            .map_err(|e| fmt_err(&format!("SetOutputType({chosen_name})"), &e))?;
    }
    let packed = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0) };
    let w = (packed >> 32) as u32;
    let h = (packed & 0xFFFF_FFFF) as u32;
    let mut area = [0u8; 16];
    let aperture = unsafe {
        if mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
            let aw = u32::from_le_bytes([area[8], area[9], area[10], area[11]]);
            let ah = u32::from_le_bytes([area[12], area[13], area[14], area[15]]);
            Some((aw, ah))
        } else {
            None
        }
    };
    Ok((subtypes, chosen_name, w, h, aperture))
}

unsafe fn make_sample(au: &[u8], pts_hns: i64) -> Result<IMFSample, String> {
    unsafe {
        let sample = MFCreateSample().map_err(|e| fmt_err("MFCreateSample", &e))?;
        let buf = MFCreateMemoryBuffer(au.len() as u32).map_err(|e| fmt_err("MFCreateMemoryBuffer", &e))?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None).map_err(|e| fmt_err("IMFMediaBuffer::Lock", &e))?;
        std::ptr::copy_nonoverlapping(au.as_ptr(), ptr, au.len());
        buf.Unlock().map_err(|e| fmt_err("IMFMediaBuffer::Unlock", &e))?;
        buf.SetCurrentLength(au.len() as u32).map_err(|e| fmt_err("SetCurrentLength", &e))?;
        sample.AddBuffer(&buf).map_err(|e| fmt_err("AddBuffer", &e))?;
        sample.SetSampleTime(pts_hns).map_err(|e| fmt_err("SetSampleTime", &e))?;
        sample.SetSampleDuration(333_333).map_err(|e| fmt_err("SetSampleDuration", &e))?;
        Ok(sample)
    }
}

pub fn run_child(args: &[String]) -> ExitCode {
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_err() {
        return ExitCode::from(3);
    }

    let mut luid_u64: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--luid" && i + 1 < args.len() {
            luid_u64 = u64::from_str_radix(&args[i + 1], 16).ok();
            i += 2;
        } else {
            i += 1;
        }
    }

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut stdout = io::stdout().lock();

    if writeln!(stdout, "HELLO").is_err() || stdout.flush().is_err() {
        return ExitCode::from(1);
    }

    let mut _held_pool: Option<P010Pool> = None;
    let mut _held_mft: Option<IMFTransform> = None;
    let mut _held_dev: Option<ID3D11Device> = None;
    let mut _held_ctx: Option<ID3D11DeviceContext> = None;
    let mut _held_mgr: Option<IMFDXGIDeviceManager> = None;
    let mut mf_started = false;
    let mut com_started = false;

    while let Some(Ok(line)) = lines.next() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        if parts[0] == "QUIT" {
            drop(_held_mft.take());
            drop(_held_pool.take());
            drop(_held_mgr.take());
            drop(_held_ctx.take());
            drop(_held_dev.take());
            if mf_started {
                unsafe {
                    let _ = MFShutdown();
                }
            }
            if com_started {
                unsafe {
                    CoUninitialize();
                }
            }
            let _ = writeln!(stdout, "BYE");
            let _ = stdout.flush();
            return ExitCode::SUCCESS;
        }

        if parts[0] == "RUN" && parts.len() >= 2 {
            let raw_file: u64 = match parts[1].parse() {
                Ok(v) => v,
                Err(_) => {
                    let _ = writeln!(stdout, "ERR handle fichier invalide");
                    let _ = stdout.flush();
                    continue;
                }
            };
            let res: Result<String, String> = (|| {
                let target_luid = luid_u64.ok_or("luid manquant")?;
                let mut file_bytes = Vec::new();
                {
                    let owned = unsafe { OwnedHandle::from_raw_handle(raw_file as usize as *mut _) };
                    let mut f = File::from(owned);
                    f.read_to_end(&mut file_bytes).map_err(|e| format!("lecture h265: {e}"))?;
                }
                let aus = split_hevc_access_units(&file_bytes);
                if aus.is_empty() {
                    return Err("aucune unite d'acces HEVC trouvee".into());
                }

                unsafe {
                    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                    if hr.is_ok() {
                        com_started = true;
                    }
                    MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(|e| fmt_err("MFStartup", &e))?;
                    mf_started = true;

                    let factory: IDXGIFactory4 =
                        CreateDXGIFactory1().map_err(|e| fmt_err("CreateDXGIFactory1", &e))?;
                    let luid = LUID {
                        LowPart: (target_luid & 0xFFFF_FFFF) as u32,
                        HighPart: (target_luid >> 32) as i32,
                    };
                    let adapter: IDXGIAdapter3 =
                        factory.EnumAdapterByLuid(luid).map_err(|e| fmt_err("EnumAdapterByLuid", &e))?;

                    let mut device = None;
                    let mut context = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        Default::default(),
                        D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                        Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .map_err(|e| fmt_err("D3D11CreateDevice", &e))?;
                    let device = device.ok_or("D3D11CreateDevice: device None")?;
                    let context = context.ok_or("D3D11CreateDevice: context None")?;
                    let mt: ID3D11Multithread = device.cast().map_err(|e| fmt_err("ID3D11Multithread", &e))?;
                    let _ = mt.SetMultithreadProtected(true);
                    let context4: ID3D11DeviceContext4 =
                        context.cast().map_err(|e| fmt_err("ID3D11DeviceContext4", &e))?;

                    // Mesure VRAM locale pour un pool P010 (3 slots) en 1080p et en 4K.
                    let vram_base_1080 = query_vram(&adapter);
                    let p1080 = create_p010_pool(&device, 1920, 1080, POOL_SLOTS)?;
                    context.Flush();
                    let vram_after_1080 = query_vram(&adapter);
                    let delta_1080 = vram_after_1080.saturating_sub(vram_base_1080);
                    drop(p1080);
                    context.Flush();

                    let vram_base_4k = query_vram(&adapter);
                    let p4k = create_p010_pool(&device, 3840, 2160, POOL_SLOTS)?;
                    context.Flush();
                    let vram_after_4k = query_vram(&adapter);
                    let delta_4k = vram_after_4k.saturating_sub(vram_base_4k);
                    drop(p4k);
                    context.Flush();

                    let mut token = 0u32;
                    let mut manager = None;
                    MFCreateDXGIDeviceManager(&mut token, &mut manager)
                        .map_err(|e| fmt_err("MFCreateDXGIDeviceManager", &e))?;
                    let manager = manager.ok_or("IMFDXGIDeviceManager None")?;
                    manager.ResetDevice(&device, token).map_err(|e| fmt_err("ResetDevice", &e))?;

                    // Enumeration et activation MFT HEVC.
                    let input_info = MFT_REGISTER_TYPE_INFO {
                        guidMajorType: MFMediaType_Video,
                        guidSubtype: MFVideoFormat_HEVC,
                    };
                    let flags = MFT_ENUM_FLAG_SYNCMFT
                        | MFT_ENUM_FLAG_ASYNCMFT
                        | MFT_ENUM_FLAG_HARDWARE
                        | MFT_ENUM_FLAG_LOCALMFT
                        | MFT_ENUM_FLAG_SORTANDFILTER;
                    let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
                    let mut count = 0u32;
                    MFTEnumEx(
                        MFT_CATEGORY_VIDEO_DECODER,
                        flags,
                        Some(&input_info),
                        None,
                        &mut activates,
                        &mut count,
                    )
                    .map_err(|e| fmt_err("MFTEnumEx HEVC", &e))?;
                    if count == 0 || activates.is_null() {
                        if !activates.is_null() {
                            CoTaskMemFree(Some(activates.cast()));
                        }
                        return Err("MFTEnumEx HEVC: aucun decodeur trouve".into());
                    }
                    let slice = std::slice::from_raw_parts_mut(activates, count as usize);
                    let mut mft_opt: Option<(IMFTransform, String)> = None;
                    let mut last_err = String::new();
                    for slot in slice.iter_mut() {
                        if let Some(act) = slot.take() {
                            let mut pw = windows::core::PWSTR::null();
                            let mut len = 0u32;
                            let fname = if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pw, &mut len).is_ok()
                                && !pw.is_null()
                            {
                                let s = pw.to_string().unwrap_or_default();
                                CoTaskMemFree(Some(pw.0.cast()));
                                s
                            } else {
                                "unknown".into()
                            };
                            match act.ActivateObject::<IMFTransform>() {
                                Ok(t) => {
                                    mft_opt = Some((t, fname));
                                    break;
                                }
                                Err(e) => {
                                    last_err = fmt_err(&format!("ActivateObject({fname})"), &e);
                                }
                            }
                        }
                    }
                    CoTaskMemFree(Some(activates.cast()));
                    let (mft, mft_name) = mft_opt.ok_or_else(|| {
                        if last_err.is_empty() {
                            "aucune MFT HEVC activable".into()
                        } else {
                            last_err
                        }
                    })?;

                    if let Ok(attrs) = mft.GetAttributes() {
                        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                            let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                        }
                    }
                    let d3d11_aware = mft
                        .GetAttributes()
                        .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE))
                        .map(|v| v != 0)
                        .unwrap_or(false);
                    if !d3d11_aware {
                        return Err(format!("MFT {mft_name} non D3D11 aware"));
                    }
                    mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                        .map_err(|e| fmt_err("MFT_MESSAGE_SET_D3D_MANAGER", &e))?;

                    let in_type = MFCreateMediaType().map_err(|e| fmt_err("MFCreateMediaType", &e))?;
                    in_type
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                        .map_err(|e| fmt_err("SetGUID major", &e))?;
                    in_type
                        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)
                        .map_err(|e| fmt_err("SetGUID subtype", &e))?;
                    let fsize = (1916u64 << 32) | 1080u64;
                    in_type
                        .SetUINT64(&MF_MT_FRAME_SIZE, fsize)
                        .map_err(|e| fmt_err("SetUINT64 frame_size", &e))?;
                    mft.SetInputType(0, &in_type, 0).map_err(|e| fmt_err("SetInputType HEVC", &e))?;

                    let (init_subtypes, mut chosen_sub, mut out_w, mut out_h, mut aperture) =
                        list_and_select_output(&mft, true)?;
                    let mut post_change_subtypes: Vec<String> = Vec::new();

                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                        .map_err(|e| fmt_err("BEGIN_STREAMING", &e))?;
                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                        .map_err(|e| fmt_err("START_OF_STREAM", &e))?;

                    // Decodage jusqu'a la 1re image.
                    let mut first_sample: Option<IMFSample> = None;
                    let mut au_idx = 0usize;
                    let mut drained = false;
                    for _step in 0..200 {
                        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                            dwStreamID: 0,
                            pSample: ManuallyDrop::new(None),
                            dwStatus: 0,
                            pEvents: ManuallyDrop::new(None),
                        }];
                        let mut status = 0u32;
                        let r = mft.ProcessOutput(0, &mut out_buf, &mut status);
                        let sample = ManuallyDrop::take(&mut out_buf[0].pSample);
                        let _events = ManuallyDrop::take(&mut out_buf[0].pEvents);
                        match r {
                            Ok(()) => {
                                if let Some(s) = sample {
                                    first_sample = Some(s);
                                    break;
                                }
                            }
                            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                                let (subs, ch, w, h, ap) = list_and_select_output(&mft, true)?;
                                post_change_subtypes = subs;
                                chosen_sub = ch;
                                out_w = w;
                                out_h = h;
                                aperture = ap;
                            }
                            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                                if au_idx < aus.len() {
                                    let s = make_sample(aus[au_idx], (au_idx as i64) * 333_333)?;
                                    mft.ProcessInput(0, &s, 0).map_err(|e| fmt_err("ProcessInput", &e))?;
                                    au_idx += 1;
                                } else if !drained {
                                    mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                                        .map_err(|e| fmt_err("COMMAND_DRAIN", &e))?;
                                    drained = true;
                                } else {
                                    break;
                                }
                            }
                            Err(e) => return Err(fmt_err("ProcessOutput", &e)),
                        }
                    }

                    let sample = first_sample.ok_or("aucune image decodee par la MFT HEVC")?;
                    let buf = sample.GetBufferByIndex(0).map_err(|e| fmt_err("GetBufferByIndex", &e))?;
                    let dxgi: IMFDXGIBuffer =
                        buf.cast().map_err(|e| fmt_err("cast IMFDXGIBuffer (pas de decodage materiel)", &e))?;
                    let mut raw_tex = std::ptr::null_mut();
                    dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw_tex)
                        .map_err(|e| fmt_err("IMFDXGIBuffer::GetResource", &e))?;
                    let src_tex = ID3D11Texture2D::from_raw(raw_tex);
                    let subresource = dxgi.GetSubresourceIndex().map_err(|e| fmt_err("GetSubresourceIndex", &e))?;
                    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                    src_tex.GetDesc(&mut src_desc);

                    let fmt_str = if src_desc.Format == DXGI_FORMAT_P010 {
                        "P010"
                    } else if src_desc.Format == DXGI_FORMAT_NV12 {
                        "NV12"
                    } else {
                        "OTHER"
                    };
                    if src_desc.Format != DXGI_FORMAT_P010 {
                        return Err(format!(
                            "sortie MFT non P010: DXGI_FORMAT={} ({fmt_str}), init=[{}], post_change=[{}]",
                            src_desc.Format.0,
                            init_subtypes.join(","),
                            post_change_subtypes.join(",")
                        ));
                    }

                    // Creation du pool P010 partage 1916x1080 (zone affichee) et copie GPU.
                    let copy_w = 1916u32.min(src_desc.Width);
                    let copy_h = 1080u32.min(src_desc.Height);
                    let pool = create_p010_pool(&device, copy_w, copy_h, POOL_SLOTS)?;
                    let src_box = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: copy_w,
                        bottom: copy_h,
                        back: 1,
                    };
                    context.CopySubresourceRegion(&pool.textures[0], 0, 0, 0, 0, &src_tex, subresource, Some(&src_box));
                    context4.Signal(&pool.fence, 1).map_err(|e| fmt_err("Signal fence", &e))?;
                    context.Flush();

                    let h0 = pool.handles[0].0.0 as usize as u64;
                    let h1 = pool.handles[1].0.0 as usize as u64;
                    let h2 = pool.handles[2].0.0 as usize as u64;
                    let hf = pool.fence_handle.0.0 as usize as u64;
                    let ap_str = aperture
                        .map(|(w, h)| format!("{w}x{h}"))
                        .unwrap_or_else(|| "none".into());
                    let msg = format!(
                        "OK w={} h={} coded={}x{} out_mt={}x{} ap={} fmt={}({}) mft={} init={} post={} chosen={} h0={} h1={} h2={} hf={} vram1080={} vram4k={}",
                        copy_w,
                        copy_h,
                        src_desc.Width,
                        src_desc.Height,
                        out_w,
                        out_h,
                        ap_str,
                        fmt_str,
                        DXGI_FORMAT(src_desc.Format.0).0,
                        mft_name.replace(' ', "_"),
                        init_subtypes.join(","),
                        if post_change_subtypes.is_empty() { "-".into() } else { post_change_subtypes.join(",") },
                        chosen_sub,
                        h0,
                        h1,
                        h2,
                        hf,
                        delta_1080,
                        delta_4k,
                    );
                    _held_pool = Some(pool);
                    _held_mft = Some(mft);
                    _held_mgr = Some(manager);
                    _held_ctx = Some(context);
                    _held_dev = Some(device);
                    Ok(msg)
                }
            })();

            let line_out = match res {
                Ok(m) => m,
                Err(e) => format!("ERR {}", e.replace(['\r', '\n'], " ")),
            };
            if writeln!(stdout, "{line_out}").is_err() || stdout.flush().is_err() {
                return ExitCode::from(2);
            }
        }
    }
    ExitCode::SUCCESS
}
