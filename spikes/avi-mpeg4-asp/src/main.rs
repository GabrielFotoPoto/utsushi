//! Spike autonome : validation du decodeur Windows `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`)
//! sur un flux AVI Xvid MPEG-4 ASP L5 avec B-frames et packed bitstream (hors code de production).
#![allow(unsafe_code)]

use std::ffi::{OsString, c_void};
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;

use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HMODULE, LocalFree};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFShutdown, IMFTransform, MF_E_NO_MORE_TYPES,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFVideoFormat_I420,
    MFVideoFormat_IYUV, MFVideoFormat_NV12, MFVideoFormat_YUY2, MFVideoFormat_YV12,
    MFVideoInterlace_Progressive, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{
    GetTokenInformation, PSID, SECURITY_CAPABILITIES, TOKEN_QUERY, TokenIsAppContainer,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IClassFactory};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, PWSTR};

const CLSID_MPEG4S_DECODER_MFT: GUID = GUID::from_u128(0x5686a0d9_fe39_409f_9dff_3fdbc849f9f5);
const DLL_NAME: &str = "mp4sdecd.dll";

// MFVideoFormat_MP4V = FCC('MP4V') = {5634504D-0000-0010-8000-00AA00389B71}
const MF_VIDEO_FORMAT_MP4V: GUID = GUID::from_u128(0x5634504d_0000_0010_8000_00aa00389b71);

struct VideoPacket {
    data: Vec<u8>,
    is_keyframe: bool,
    index: usize,
}

#[derive(Debug)]
struct FrameSummary {
    pts_100ns: i64,
    byte_len: usize,
    y_mean: f64,
    y_top_left_mean: f64,
    y_bottom_right_mean: f64,
    checksum: u64,
}

fn parse_avi_video_packets(avi: &[u8]) -> Result<Vec<VideoPacket>, String> {
    if avi.len() < 12 || &avi[0..4] != b"RIFF" || &avi[8..12] != b"AVI " {
        return Err("Pas un fichier RIFF AVI".into());
    }
    let mut movi_start = None;
    let mut movi_end = None;
    let mut idx1_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= avi.len() {
        let fourcc = &avi[pos..pos + 4];
        let size = u32::from_le_bytes(avi[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(size).min(avi.len());
        if fourcc == b"LIST" && data_start + 4 <= data_end {
            let list_type = &avi[data_start..data_start + 4];
            if list_type == b"movi" {
                movi_start = Some(data_start + 4);
                movi_end = Some(data_end);
            }
        } else if fourcc == b"idx1" {
            idx1_slice = Some(&avi[data_start..data_end]);
        }
        pos = data_start.saturating_add(size + (size & 1));
    }

    let (mstart, mend) = match (movi_start, movi_end) {
        (Some(s), Some(e)) => (s, e),
        _ => return Err("LIST movi introuvable".into()),
    };

    // Collect keyframe flags per video chunk from idx1 (00dc or 00db).
    let mut keyframe_flags = Vec::new();
    if let Some(idx) = idx1_slice {
        for entry in idx.chunks_exact(16) {
            let id = &entry[0..4];
            if id == b"00dc" || id == b"00db" {
                let flags = u32::from_le_bytes(entry[4..8].try_into().unwrap());
                keyframe_flags.push((flags & 0x10) != 0);
            }
        }
    }

    let mut packets = Vec::new();
    let mut cpos = mstart;
    let mut vid_idx = 0usize;
    while cpos + 8 <= mend {
        let id = &avi[cpos..cpos + 4];
        let size = u32::from_le_bytes(avi[cpos + 4..cpos + 8].try_into().unwrap()) as usize;
        let dstart = cpos + 8;
        let dend = dstart.saturating_add(size).min(mend);
        if id == b"00dc" || id == b"00db" {
            let is_kf = keyframe_flags.get(vid_idx).copied().unwrap_or(vid_idx == 0);
            packets.push(VideoPacket {
                data: avi[dstart..dend].to_vec(),
                is_keyframe: is_kf,
                index: vid_idx,
            });
            vid_idx += 1;
        }
        cpos = dstart.saturating_add(size + (size & 1));
    }
    Ok(packets)
}

fn system32_dir() -> Result<PathBuf, String> {
    let mut buf = vec![0u16; 260];
    loop {
        let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
        if len == 0 {
            return Err("GetSystemDirectoryW a echoue".into());
        }
        if len < buf.len() {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        buf.resize(len + 1, 0);
    }
}

fn load_mpeg4s_mft() -> Result<(HMODULE, IMFTransform), String> {
    let dll_path = system32_dir()?.join(DLL_NAME);
    let wide: Vec<u16> = dll_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let module = unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map_err(|e| format!("LoadLibraryExW({}): {e}", dll_path.display()))?;

    let proc = unsafe { GetProcAddress(module, PCSTR(c"DllGetClassObject".as_ptr().cast())) };
    let Some(proc_fn) = proc else {
        unsafe {
            let _ = FreeLibrary(module);
        }
        return Err("DllGetClassObject introuvable".into());
    };

    type DllGetClassObjectFn =
        unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    let get_class_obj: DllGetClassObjectFn = unsafe { std::mem::transmute(proc_fn) };

    let mut factory_ptr: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        get_class_obj(
            &CLSID_MPEG4S_DECODER_MFT,
            &IClassFactory::IID,
            &mut factory_ptr,
        )
    };
    if hr.is_err() || factory_ptr.is_null() {
        unsafe {
            let _ = FreeLibrary(module);
        }
        return Err(format!("DllGetClassObject a echoue: 0x{:08X}", hr.0 as u32));
    }
    let factory: IClassFactory = unsafe { IClassFactory::from_raw(factory_ptr) };
    let transform: IMFTransform = unsafe { factory.CreateInstance(None) }
        .map_err(|e| format!("IClassFactory::CreateInstance(IMFTransform): {e}"))?;
    Ok((module, transform))
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn subtype_name(g: GUID) -> String {
    if g == MFVideoFormat_NV12 {
        "NV12".into()
    } else if g == MFVideoFormat_YV12 {
        "YV12".into()
    } else if g == MFVideoFormat_I420 {
        "I420".into()
    } else if g == MFVideoFormat_IYUV {
        "IYUV".into()
    } else if g == MFVideoFormat_YUY2 {
        "YUY2".into()
    } else {
        format!("{g:?}")
    }
}

fn configure_mft(
    transform: &IMFTransform,
    input_subtype: GUID,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
) -> Result<(String, bool, u32), String> {
    let in_type: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| format!("{e}"))?;
    unsafe {
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| format!("SetGUID MAJOR: {e}"))?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &input_subtype)
            .map_err(|e| format!("SetGUID SUBTYPE: {e}"))?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
            .map_err(|e| format!("SetUINT64 FRAME_SIZE: {e}"))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps_num, fps_den))
            .map_err(|e| format!("SetUINT64 FRAME_RATE: {e}"))?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| format!("SetUINT32 INTERLACE: {e}"))?;
        transform.SetInputType(0, &in_type, 0)
            .map_err(|e| format!("SetInputType(MP4V): {e}"))?;
    }

    let mut available = Vec::new();
    let mut chosen_type: Option<(IMFMediaType, String)> = None;
    let mut idx = 0u32;
    loop {
        match unsafe { transform.GetOutputAvailableType(0, idx) } {
            Ok(mt) => {
                let st = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
                let name = subtype_name(st);
                available.push(name.clone());
                if st == MFVideoFormat_NV12 {
                    chosen_type = Some((mt, name));
                } else if chosen_type.is_none()
                    && (st == MFVideoFormat_I420 || st == MFVideoFormat_IYUV || st == MFVideoFormat_YV12 || st == MFVideoFormat_YUY2)
                {
                    chosen_type = Some((mt, name));
                }
                idx += 1;
            }
            Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
            Err(e) => return Err(format!("GetOutputAvailableType({idx}): {e}")),
        }
    }
    println!("  Output subtypes disponibles: {:?}", available);
    let (out_type, out_name) = chosen_type.ok_or("Aucun sous-type de sortie YUV supporte")?;
    unsafe {
        transform
            .SetOutputType(0, &out_type, 0)
            .map_err(|e| format!("SetOutputType({out_name}): {e}"))?;
    }
    let out_info = unsafe { transform.GetOutputStreamInfo(0) }
        .map_err(|e| format!("GetOutputStreamInfo: {e}"))?;
    let provides_samples = (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
    println!(
        "  Output choisi: {out_name}, cbSize={}, provides_samples={provides_samples}",
        out_info.cbSize
    );
    Ok((out_name, provides_samples, out_info.cbSize))
}

fn summarize_sample(sample: &IMFSample, width: usize, height: usize) -> Result<FrameSummary, String> {
    let pts = unsafe { sample.GetSampleTime() }.unwrap_or(-1);
    let buf: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;
    let mut ptr_data: *mut u8 = ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe { buf.Lock(&mut ptr_data, None, Some(&mut cur_len)) }
        .map_err(|e| format!("Lock: {e}"))?;
    let slice = unsafe { std::slice::from_raw_parts(ptr_data, cur_len as usize) };
    let y_len = (width * height).min(slice.len());
    let y_sum: u64 = slice[..y_len].iter().map(|&b| b as u64).sum();
    let y_mean = if y_len > 0 {
        y_sum as f64 / y_len as f64
    } else {
        0.0
    };
    let mut tl_sum = 0u64;
    let mut tl_cnt = 0u64;
    let mut br_sum = 0u64;
    let mut br_cnt = 0u64;
    if y_len >= width * height {
        for r in 0..height / 2 {
            for c in 0..width / 2 {
                tl_sum += slice[r * width + c] as u64;
                tl_cnt += 1;
            }
        }
        for r in height / 2..height {
            for c in width / 2..width {
                br_sum += slice[r * width + c] as u64;
                br_cnt += 1;
            }
        }
    }
    let mut hash: u64 = 14695981039346656037;
    for &b in &slice[..y_len] {
        hash ^= b as u64;
        hash = hash.wrapping_mul(1099511628211);
    }
    unsafe {
        let _ = buf.Unlock();
    }
    Ok(FrameSummary {
        pts_100ns: pts,
        byte_len: cur_len as usize,
        y_mean,
        y_top_left_mean: if tl_cnt > 0 { tl_sum as f64 / tl_cnt as f64 } else { 0.0 },
        y_bottom_right_mean: if br_cnt > 0 { br_sum as f64 / br_cnt as f64 } else { 0.0 },
        checksum: hash,
    })
}

fn drain_outputs(
    transform: &IMFTransform,
    provides_samples: bool,
    min_out_size: u32,
    width: usize,
    height: usize,
    out: &mut Vec<FrameSummary>,
    stream_changes: &mut usize,
) -> Result<(), String> {
    loop {
        let mut status = 0u32;
        let alloc_sample = if provides_samples {
            None
        } else {
            let s = unsafe { MFCreateSample() }.map_err(|e| format!("{e}"))?;
            let b = unsafe { MFCreateMemoryBuffer(min_out_size.max((width * height * 3 / 2) as u32)) }
                .map_err(|e| format!("{e}"))?;
            unsafe { s.AddBuffer(&b) }.map_err(|e| format!("{e}"))?;
            Some(s)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(alloc_sample),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];
        let res = unsafe { transform.ProcessOutput(0, &mut buffers, &mut status) };
        let got_sample = unsafe { std::mem::ManuallyDrop::take(&mut buffers[0].pSample) };
        let _events = unsafe { std::mem::ManuallyDrop::take(&mut buffers[0].pEvents) };
        match res {
            Ok(()) => {
                if let Some(s) = got_sample {
                    out.push(summarize_sample(&s, width, height)?);
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                *stream_changes += 1;
                let mt = unsafe { transform.GetOutputAvailableType(0, 0) }
                    .map_err(|e| format!("StreamChange GetOutputAvailableType: {e}"))?;
                unsafe { transform.SetOutputType(0, &mt, 0) }
                    .map_err(|e| format!("StreamChange SetOutputType: {e}"))?;
            }
            Err(e) => return Err(format!("ProcessOutput: {e}")),
        }
    }
    Ok(())
}

fn feed_and_drain(
    transform: &IMFTransform,
    packets: &[VideoPacket],
    provides_samples: bool,
    min_out_size: u32,
    width: usize,
    height: usize,
    skip_nvop: bool,
) -> Result<(Vec<FrameSummary>, usize, usize), String> {
    let mut frames = Vec::new();
    let mut stream_changes = 0usize;
    let mut skipped_nvop = 0usize;
    let frame_dur_100ns: i64 = 333_667; // 1001 / 30000 s

    for pkt in packets {
        if skip_nvop && pkt.data.len() <= 10 {
            skipped_nvop += 1;
            continue;
        }
        let sample = unsafe { MFCreateSample() }.map_err(|e| format!("{e}"))?;
        let buf = unsafe { MFCreateMemoryBuffer(pkt.data.len() as u32) }.map_err(|e| format!("{e}"))?;
        let mut p: *mut u8 = ptr::null_mut();
        unsafe {
            buf.Lock(&mut p, None, None).map_err(|e| format!("{e}"))?;
            ptr::copy_nonoverlapping(pkt.data.as_ptr(), p, pkt.data.len());
            buf.Unlock().map_err(|e| format!("{e}"))?;
            buf.SetCurrentLength(pkt.data.len() as u32).map_err(|e| format!("{e}"))?;
            sample.AddBuffer(&buf).map_err(|e| format!("{e}"))?;
            sample
                .SetSampleTime((pkt.index as i64) * frame_dur_100ns)
                .map_err(|e| format!("{e}"))?;
            sample
                .SetSampleDuration(frame_dur_100ns)
                .map_err(|e| format!("{e}"))?;
        }
        loop {
            match unsafe { transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    drain_outputs(
                        transform,
                        provides_samples,
                        min_out_size,
                        width,
                        height,
                        &mut frames,
                        &mut stream_changes,
                    )?;
                }
                Err(e) => return Err(format!("ProcessInput(pkt {}): {e}", pkt.index)),
            }
        }
        drain_outputs(
            transform,
            provides_samples,
            min_out_size,
            width,
            height,
            &mut frames,
            &mut stream_changes,
        )?;
    }

    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
    }
    drain_outputs(
        transform,
        provides_samples,
        min_out_size,
        width,
        height,
        &mut frames,
        &mut stream_changes,
    )?;

    Ok((frames, stream_changes, skipped_nvop))
}

fn analyze_frames(label: &str, frames: &[FrameSummary]) {
    let mut non_monotonic = 0usize;
    let mut unique_hashes = std::collections::HashSet::new();
    let mut duplicates_adjacent = 0usize;
    for i in 0..frames.len() {
        unique_hashes.insert(frames[i].checksum);
        if i > 0 {
            if frames[i].pts_100ns <= frames[i - 1].pts_100ns {
                non_monotonic += 1;
            }
            if frames[i].checksum == frames[i - 1].checksum {
                duplicates_adjacent += 1;
            }
        }
    }
    println!(
        "[{label}] frames={}, unique_hashes={}, adjacent_dups={}, non_monotonic_pts={}",
        frames.len(),
        unique_hashes.len(),
        duplicates_adjacent,
        non_monotonic
    );
    for (i, f) in frames.iter().take(6).enumerate() {
        println!(
            "  frame[{i}]: pts={} bytes={} y_mean={:.2} tl={:.2} br={:.2} hash={:016x}",
            f.pts_100ns, f.byte_len, f.y_mean, f.y_top_left_mean, f.y_bottom_right_mean, f.checksum
        );
    }
    if frames.len() > 6 {
        let last = frames.last().unwrap();
        println!(
            "  frame[{}]: pts={} bytes={} y_mean={:.2} tl={:.2} br={:.2} hash={:016x}",
            frames.len() - 1,
            last.pts_100ns,
            last.byte_len,
            last.y_mean,
            last.y_top_left_mean,
            last.y_bottom_right_mean,
            last.checksum
        );
    }
}

fn is_in_appcontainer() -> Result<bool, String> {
    let mut token = windows::Win32::Foundation::HANDLE::default();
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
    let mut is_ac: u32 = 0;
    let mut ret_len: u32 = 0;
    let res = unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&mut is_ac as *mut u32).cast()),
            std::mem::size_of::<u32>() as u32,
            &mut ret_len,
        )
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    res.map_err(|e| format!("GetTokenInformation: {e}"))?;
    Ok(is_ac != 0)
}

fn run_decode_suite(avi_bytes: &[u8], tag: &str) -> Result<(), String> {
    let in_ac = is_in_appcontainer().unwrap_or(false);
    println!("=== Suite [{tag}] (in_appcontainer={in_ac}) ===");
    let packets = parse_avi_video_packets(avi_bytes)?;
    let nvop_count = packets.iter().filter(|p| p.data.len() <= 10).count();
    let kf_indices: Vec<usize> = packets
        .iter()
        .filter(|p| p.is_keyframe)
        .map(|p| p.index)
        .collect();
    println!(
        "  AVI packets={}, nvop(<=10B)={}, keyframes={:?}",
        packets.len(),
        nvop_count,
        kf_indices
    );

    let hr_com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com_ok = hr_com.is_ok();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| format!("MFStartup: {e}"))?;

    let res = (|| -> Result<(), String> {
        let (module, transform) = load_mpeg4s_mft()?;
        let d3d11_aware = unsafe { transform.GetAttributes() }
            .ok()
            .and_then(|a| unsafe { a.GetUINT32(&MF_SA_D3D11_AWARE) }.ok())
            .unwrap_or(0);
        println!("  MFT chargee OK (mp4sdecd.dll), MF_SA_D3D11_AWARE={d3d11_aware}");

        let (_out_name, provides_samples, min_out_size) =
            configure_mft(&transform, MF_VIDEO_FORMAT_MP4V, 512, 272, 30000, 1001)?;

        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }

        // Test A : flux packed bitstream complet (avec les 29 N-VOPs)
        let (frames_packed, sc_a, _) = feed_and_drain(
            &transform,
            &packets,
            provides_samples,
            min_out_size,
            512,
            272,
            false,
        )?;
        println!("  Test A (packed + N-VOPs): stream_changes={sc_a}");
        analyze_frames("Test A packed", &frames_packed);

        // Test B : FLUSH + seek vers la 2e keyframe
        let seek_kf = kf_indices.get(1).copied().unwrap_or(0);
        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)
                .map_err(|e| format!("MFT_MESSAGE_COMMAND_FLUSH: {e}"))?;
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        let (frames_seek, sc_b, _) = feed_and_drain(
            &transform,
            &packets[seek_kf..],
            provides_samples,
            min_out_size,
            512,
            272,
            false,
        )?;
        println!(
            "  Test B (FLUSH + seek kf@{seek_kf}, {} pkts): stream_changes={sc_b}",
            packets.len() - seek_kf
        );
        analyze_frames("Test B seek", &frames_seek);

        // Test C : meme flux en filtrant les N-VOPs (comparaison)
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        let (frames_no_nvop, _sc_c, skipped) = feed_and_drain(
            &transform,
            &packets,
            provides_samples,
            min_out_size,
            512,
            272,
            true,
        )?;
        println!("  Test C (sans N-VOPs, skipped={skipped}):");
        analyze_frames("Test C no-nvop", &frames_no_nvop);

        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(sd) = transform.cast::<IMFShutdown>() {
                let _ = sd.Shutdown();
            }
        }
        drop(transform);
        unsafe {
            let _ = FreeLibrary(module);
        }
        Ok(())
    })();

    unsafe {
        let _ = MFShutdown();
        if com_ok {
            CoUninitialize();
        }
    }
    res
}

fn spawn_in_appcontainer(exe: &Path, avi_bytes: &[u8]) -> Result<(), String> {
    let profile_name: Vec<u16> = "utsushi.decode"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let display_name: Vec<u16> = "Utsushi Decode"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let desc: Vec<u16> = "Utsushi decode AppContainer"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let sid: PSID = match unsafe {
        CreateAppContainerProfile(
            PCWSTR(profile_name.as_ptr()),
            PCWSTR(display_name.as_ptr()),
            PCWSTR(desc.as_ptr()),
            None,
        )
    } {
        Ok(s) => s,
        Err(_) => unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(profile_name.as_ptr())) }
            .map_err(|e| format!("DeriveAppContainerSidFromAppContainerName: {e}"))?,
    };

    // Prepare anonymous pipe for stdin to feed AVI bytes without filesystem access in AppContainer.
    let mut stdin_read = windows::Win32::Foundation::HANDLE::default();
    let mut stdin_write = windows::Win32::Foundation::HANDLE::default();
    let sa = windows::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    unsafe {
        windows::Win32::System::Pipes::CreatePipe(&mut stdin_read, &mut stdin_write, Some(&sa), 0)
            .map_err(|e| format!("CreatePipe: {e}"))?;
        windows::Win32::Foundation::SetHandleInformation(
            stdin_write,
            windows::Win32::Foundation::HANDLE_FLAG_INHERIT.0,
            windows::Win32::Foundation::HANDLE_FLAGS(0),
        )
        .map_err(|e| format!("SetHandleInformation: {e}"))?;
    }

    // Build PROC_THREAD_ATTRIBUTE_LIST with SECURITY_CAPABILITIES (0 capabilities).
    let mut attr_size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut attr_size) };
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = windows::Win32::System::Threading::LPPROC_THREAD_ATTRIBUTE_LIST(
        attr_buf.as_mut_ptr().cast(),
    );
    unsafe { InitializeProcThreadAttributeList(Some(attr_list), 1, None, &mut attr_size) }
        .map_err(|e| format!("InitializeProcThreadAttributeList: {e}"))?;

    let mut sec_caps = SECURITY_CAPABILITIES {
        AppContainerSid: sid,
        Capabilities: ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            Some((&mut sec_caps as *mut SECURITY_CAPABILITIES).cast()),
            std::mem::size_of::<SECURITY_CAPABILITIES>(),
            None,
            None,
        )
        .map_err(|e| format!("UpdateProcThreadAttribute: {e}"))?;
    }

    let stdout_h = unsafe {
        windows::Win32::System::Console::GetStdHandle(windows::Win32::System::Console::STD_OUTPUT_HANDLE)
    }
    .map_err(|e| format!("GetStdHandle(OUT): {e}"))?;
    let stderr_h = unsafe {
        windows::Win32::System::Console::GetStdHandle(windows::Win32::System::Console::STD_ERROR_HANDLE)
    }
    .map_err(|e| format!("GetStdHandle(ERR): {e}"))?;

    let mut si = STARTUPINFOEXW::default();
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = stdin_read;
    si.StartupInfo.hStdOutput = stdout_h;
    si.StartupInfo.hStdError = stderr_h;
    si.lpAttributeList = attr_list;

    let mut cmdline: Vec<u16> = format!("\"{}\" --child-stdin", exe.display())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut pi = PROCESS_INFORMATION::default();

    let created = unsafe {
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            None,
            None,
            &si.StartupInfo,
            &mut pi,
        )
    };

    unsafe {
        DeleteProcThreadAttributeList(attr_list);
        let _ = CloseHandle(stdin_read);
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(sid.0)));
    }

    if let Err(e) = created {
        unsafe {
            let _ = CloseHandle(stdin_write);
        }
        return Err(format!("CreateProcessW(AppContainer): {e}"));
    }

    // Write AVI bytes to child's stdin and close write end.
    let avi_owned = avi_bytes.to_vec();
    let mut stdin_file = {
        use std::os::windows::io::FromRawHandle;
        unsafe { std::fs::File::from_raw_handle(stdin_write.0) }
    };
    let writer = std::thread::spawn(move || {
        let _ = stdin_file.write_all(&avi_owned);
        let _ = stdin_file.flush();
    });

    unsafe {
        WaitForSingleObject(pi.hProcess, INFINITE);
    }
    let _ = writer.join();
    let mut exit_code = 0u32;
    unsafe {
        let _ = GetExitCodeProcess(pi.hProcess, &mut exit_code);
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    if exit_code != 0 {
        return Err(format!("Fils AppContainer termine avec code {exit_code}"));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--child-stdin") {
        let mut buf = Vec::new();
        if let Err(e) = std::io::stdin().read_to_end(&mut buf) {
            eprintln!("Erreur lecture stdin: {e}");
            std::process::exit(2);
        }
        if let Err(e) = run_decode_suite(&buf, "AppContainer utsushi.decode") {
            eprintln!("ERREUR AppContainer: {e}");
            std::process::exit(1);
        }
        return;
    }

    let avi_path = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"spikes\avi-mpeg4-asp\ZZ-TEST-xvid-packed-mp3.avi"));
    let avi_bytes = std::fs::read(&avi_path)
        .unwrap_or_else(|e| panic!("Impossible de lire {}: {e}", avi_path.display()));

    if let Err(e) = run_decode_suite(&avi_bytes, "Host (hors AppContainer)") {
        eprintln!("ERREUR Host: {e}");
        std::process::exit(1);
    }

    // Also test inside AppContainer utsushi.decode.
    // Ensure exe is readable by ALL APPLICATION PACKAGES (icacls on spike binary only).
    let exe = std::env::current_exe().expect("current_exe");
    let _ = Command::new("icacls")
        .arg(&exe)
        .args(["/grant", "*S-1-15-2-1:(RX)"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    println!("\nLancement du meme test dans AppContainer utsushi.decode (0 capability)...");
    if let Err(e) = spawn_in_appcontainer(&exe, &avi_bytes) {
        eprintln!("ERREUR lancement AppContainer: {e}");
        std::process::exit(1);
    }
    println!("=== Tous les tests du spike ont reussi ===");
}
