//! Processus de decodage (fils). Media Foundation + DXVA -> texture D3D11 NV12 ; la tranche
//! decodee est copiee SUR LE GPU vers un pool de textures partageables (poignees NT), puis
//! signalee par une fence partagee. Aucun `Map` : le CPU ne voit jamais un pixel.
use crate::ipc::{Msg, PoolInit};
use crate::{opt, Res};
use std::sync::mpsc;
use windows::core::{Interface, HSTRING};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// `decode --file F --luid HEX --pool N [--loops K]` ; dialogue sur stdin/stdout.
pub fn run(args: &[String]) -> Res<()> {
    let file = opt(args, "--file").ok_or("--file")?;
    let luid = u64::from_str_radix(opt(args, "--luid").ok_or("--luid")?, 16)?;
    let pool_n: usize = opt(args, "--pool").unwrap_or("5").parse()?;
    let loops: u32 = opt(args, "--loops").unwrap_or("1").parse()?;
    let cpu_readback = crate::flag(args, "--cpu-readback");
    let reopen = crate::flag(args, "--reopen");
    if !(2..=8).contains(&pool_n) {
        return Err("--pool entre 2 et 8".into());
    }
    let mut out = std::io::stdout().lock();
    // Lecteur des FrameRelease : un fil, pour ne jamais bloquer le decodage sur stdin.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        while let Ok(Some((m, _))) = Msg::read(&mut stdin) {
            if tx.send(m).is_err() {
                break;
            }
        }
    });

    // SAFETY (tout le bloc) : COM / D3D11 / Media Foundation. Chaque pointeur brut vient d'un appel
    // qui vient de reussir et ne survit pas a l'objet qui le possede ; les poignees NT creees ici
    // restent ouvertes jusqu'a la fin du processus (le principal les duplique depuis nous).
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;

        let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByLuid(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 })?;
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1]),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let (dev, ctx) = (dev.ok_or("device")?, ctx.ok_or("contexte")?);
        // MF utilise le meme device depuis ses propres fils : protection obligatoire.
        let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut mgr) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
        let mgr = mgr.ok_or("gestionnaire")?;
        mgr.ResetDevice(&dev, token)?;

        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.ok_or("attributs")?;
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &mgr)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        let open = || -> windows::core::Result<IMFSourceReader> {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file), &attrs)?;
            let want = MFCreateMediaType()?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(FIRST_VIDEO, None, &want)?;
            Ok(reader)
        };
        let mut reader = open()?;
        let ty = reader.GetCurrentMediaType(FIRST_VIDEO)?;
        let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        // La matrice vient du type natif (conteneur ou VUI) quand le type decode ne la porte pas.
        let native = reader.GetNativeMediaType(FIRST_VIDEO, 0).ok();
        let from_type = ty.GetUINT32(&MF_MT_YUV_MATRIX).or_else(|_| {
            native.as_ref().map_or(Err(windows::core::Error::empty()), |n| n.GetUINT32(&MF_MT_YUV_MATRIX))
        });
        let matrix = match from_type.map(|v| v as i32) {
            Ok(v) if v == MFVideoTransferMatrix_BT709.0 => 2,
            Ok(v) if v == MFVideoTransferMatrix_BT601.0 => 1,
            _ => 0,
        };
        let full_range =
            ty.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).map(|v| v as i32 == MFNominalRange_0_255.0).unwrap_or(false);
        let decoder = decoder_name(&reader);
        let mut area = [0u8; 16];
        let aperture = ty.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok();
        eprintln!("decodeur : image {w}x{h}, ouverture d'affichage declaree : {aperture}");

        // Pool de textures NV12 partageables ; poignee en lecture seule (moindre privilege).
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE).0 as u32,
        };
        let mut pool = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..pool_n {
            let mut t = None;
            dev.CreateTexture2D(&desc, None, Some(&mut t))?;
            let t = t.ok_or("texture")?;
            handles.push(
                t.cast::<IDXGIResource1>()?.CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ.0, None)?.0 as u64,
            );
            pool.push(t);
        }
        let mut fence: Option<ID3D11Fence> = None;
        dev.cast::<ID3D11Device5>()?.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)?;
        let fence = fence.ok_or("fence")?;
        let fence_h = fence.CreateSharedHandle(None, 0x1000_0000 /* GENERIC_ALL */, None)?;
        let ctx4: ID3D11DeviceContext4 = ctx.cast()?;
        // Mesure de comparaison seulement : cout CPU d'une sortie en memoire (repli du cadrage).
        let mut staging = None;
        if cpu_readback {
            let sd = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ..desc
            };
            dev.CreateTexture2D(&sd, None, Some(&mut staging))?;
        }
        let mut sink = vec![0u8; (w as usize * 2).next_multiple_of(256) * h as usize * 3 / 2];

        Msg::PoolInit(PoolInit {
            epoch: 1,
            luid,
            width: w,
            height: h,
            matrix,
            full_range,
            handles,
            fence: fence_h.0 as u64,
            decoder,
        })
        .write(&mut out)?;

        let mut free: Vec<u32> = (0..pool_n as u32).collect();
        let (mut value, mut frames, mut base_us, mut last_us) = (0u64, 0u64, 0i64, 0i64);
        let mut loops_left = loops;
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            reader.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                loops_left -= 1;
                if loops_left == 0 {
                    break;
                }
                base_us = last_us + 1;
                if reopen {
                    reader = open()?; // contournement de la fuite observee a chaque SetCurrentPosition (HEVC)
                } else {
                    reader.SetCurrentPosition(
                        &windows::core::GUID::zeroed(),
                        &windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(0i64),
                    )?;
                }
                continue;
            }
            let Some(sample) = sample else { continue };
            // Un emplacement libre : sinon on attend un FrameRelease du principal.
            while let Ok(Msg::FrameRelease { slot, .. }) = rx.try_recv() {
                free.push(slot);
            }
            let slot = loop {
                if let Some(s) = free.pop() {
                    break s;
                }
                match rx.recv() {
                    Ok(Msg::FrameRelease { slot, .. }) => free.push(slot),
                    _ => return Ok(()), // principal parti : on s'arrete
                }
            };
            let dxgi: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let src = ID3D11Texture2D::from_raw(raw);
            let region = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            ctx.CopySubresourceRegion(
                &pool[slot as usize],
                0,
                0,
                0,
                0,
                &src,
                dxgi.GetSubresourceIndex()?,
                Some(&region),
            );
            if let Some(st) = &staging {
                ctx.CopySubresourceRegion(st, 0, 0, 0, 0, &pool[slot as usize], 0, None);
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
                let n = (m.RowPitch as usize * h as usize * 3 / 2).min(sink.len());
                std::ptr::copy_nonoverlapping(m.pData as *const u8, sink.as_mut_ptr(), n);
                ctx.Unmap(st, 0);
            }
            value += 1;
            ctx4.Signal(&fence, value)?;
            ctx.Flush();
            let pts = base_us + ts / 10;
            last_us = pts;
            frames += 1;
            Msg::FrameReady { slot, fence_val: value, pts_us: pts }.write(&mut out)?;
        }
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let vram = match adapter.cast::<IDXGIAdapter3>()?.QueryVideoMemoryInfo(
            0,
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
            &mut info,
        ) {
            Ok(()) => info.CurrentUsage,
            Err(_) => 0,
        };
        Msg::Eos { frames, handles: crate::sys::handle_count(), vram }.write(&mut out)?;
    }
    Ok(())
}

/// Nom de la MFT de decodage et indication materielle (preuve que DXVA est utilise).
unsafe fn decoder_name(reader: &IMFSourceReader) -> String {
    let get = || -> windows::core::Result<String> {
        let ex: IMFSourceReaderEx = reader.cast()?;
        let mut category = Default::default();
        let mut mft = None;
        ex.GetTransformForStream(FIRST_VIDEO, 0, Some(&mut category), &mut mft)?;
        let a = mft.ok_or(windows::core::Error::empty())?.GetAttributes()?;
        let mut buf = [0u16; 128];
        let mut n = 0u32;
        let name = if a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut n)).is_ok() {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            format!("CLSID {:?}", a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).unwrap_or_default())
        };
        let aware = a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 1;
        Ok(format!(
            "{name} (D3D11 aware: {aware}, hardware url: {})",
            a.GetItemType(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok()
        ))
    };
    get().unwrap_or_else(|e| format!("inconnue ({e})"))
}

/// `decoders` : liste les MFT de decodage H.264 / HEVC du systeme (logiciel et materiel).
pub fn list(_: &[String]) -> Res<()> {
    // SAFETY : `MFTEnumEx` alloue un tableau d'objets COM que nous liberons avec `CoTaskMemFree` apres
    // avoir pris possession de chaque element ; la tranche ne sert que pendant la boucle.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        for (label, sub) in [("H.264", MFVideoFormat_H264), ("HEVC", MFVideoFormat_HEVC)] {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
            let (mut raw, mut n) = (std::ptr::null_mut(), 0u32);
            MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL, Some(&input), None, &mut raw, &mut n)?;
            println!("{label} : {n} decodeur(s)");
            let slice = std::slice::from_raw_parts_mut(raw, n as usize);
            for act in slice.iter_mut().filter_map(Option::take) {
                let mut s = windows::core::PWSTR::null();
                let mut len = 0;
                let name = act
                    .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut s, &mut len)
                    .map(|_| s.to_string().unwrap_or_default())
                    .unwrap_or_default();
                let flags = act.GetUINT32(&MF_TRANSFORM_FLAGS_Attribute).unwrap_or(0);
                let vendor = act.GetItemType(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute).is_ok();
                println!(
                    "  - {name} (materiel: {}, async: {}, fournisseur GPU: {vendor})",
                    flags & MFT_ENUM_FLAG_HARDWARE.0 as u32 != 0,
                    flags & MFT_ENUM_FLAG_ASYNCMFT.0 as u32 != 0
                );
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(raw as *const _));
        }
    }
    Ok(())
}
