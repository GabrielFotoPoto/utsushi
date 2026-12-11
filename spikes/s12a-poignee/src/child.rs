//! Processus fils : ouvre la video avec Media Foundation soit par poignee (`IStream` sur la poignee recue,
//! aucun chemin), soit par chemin (reference de comparaison), puis decode, fait des seeks et mesure la memoire.
//! Le resultat est ecrit sur stdout en lignes `cle=valeur` lues par le principal.
use crate::handle_stream::{self, HandleStream, OwnedFile};
use crate::{flag, opt, Res};
use std::io::BufRead;
use std::sync::Arc;
use std::time::Instant;
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::{GetTokenInformation, TokenIsAppContainer, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::WriteFile;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount, OpenProcessToken};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn say(key: &str, value: impl std::fmt::Display) {
    println!("{key}={value}");
}

fn private_mb() -> f64 {
    let mut c =
        PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY : pseudo-poignee du processus courant, toujours valide ; `c` est local et sa taille est declaree.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb).ok() };
    c.PagefileUsage as f64 / 1_048_576.0
}

/// Le jeton du processus est-il celui d un AppContainer ?
fn is_appcontainer() -> bool {
    let mut token = HANDLE::default();
    let mut flag = 0u32;
    let mut len = 0u32;
    // SAFETY : pseudo-poignee du processus courant ; sorties locales dimensionnees pour un `DWORD`.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok()
            && GetTokenInformation(token, TokenIsAppContainer, Some((&raw mut flag).cast()), 4, &mut len).is_ok()
            && CloseHandle(token).is_ok()
            && flag == 1
    }
}

fn handle_count() -> u32 {
    let mut n = 0;
    // SAFETY : pseudo-poignee du processus courant ; `n` est local.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n).ok() };
    n
}

/// Empreinte FNV-1a 64 bits d'un plan de luminance (`w` x `h` octets, lignes espacees de `pitch`).
fn luma_hash(base: *const u8, pitch: usize, w: usize, h: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for row in 0..h {
        // SAFETY : l'appelant garantit que `base` couvre `h` lignes de `pitch` octets (tampon verrouille).
        let line = unsafe { std::slice::from_raw_parts(base.add(row * pitch), w) };
        for b in line {
            hash = (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

struct Source {
    /// `Some` : ouverture par poignee ; `None` : ouverture par chemin (`path`).
    file: Option<Arc<OwnedFile>>,
    path: String,
    hint: bool,
    attrs: IMFAttributes,
}

impl Source {
    fn open(&self) -> windows::core::Result<IMFSourceReader> {
        // SAFETY : appels COM ; les objets passes vivent pendant l'appel et MF prend ses propres references.
        unsafe {
            let reader = match &self.file {
                Some(file) => {
                    let bytes = MFCreateMFByteStreamOnStreamEx(&HandleStream::open(file))?;
                    if self.hint {
                        bytes
                            .cast::<IMFAttributes>()?
                            .SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from("video/mp4"))?;
                    }
                    MFCreateSourceReaderFromByteStream(&bytes, &self.attrs)?
                }
                None => MFCreateSourceReaderFromURL(&HSTRING::from(self.path.as_str()), &self.attrs)?,
            };
            let want = MFCreateMediaType()?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(FIRST_VIDEO, None, &want)?;
            Ok(reader)
        }
    }
}

/// Lit des echantillons jusqu'au premier non vide : `(horodatage en 100 ns, echantillon)` ; `None` en fin de flux.
fn next_sample(reader: &IMFSourceReader) -> windows::core::Result<Option<(i64, IMFSample)>> {
    loop {
        let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
        // SAFETY : sorties locales valides ; appel synchrone (pas de rappel).
        unsafe { reader.ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))? };
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
        if let Some(s) = sample {
            return Ok(Some((ts, s)));
        }
    }
}

fn seek(reader: &IMFSourceReader, us: i64) -> windows::core::Result<()> {
    // SAFETY : GUID nul = format d'horodatage 100 ns ; la variante vit pendant l'appel.
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(us * 10)) }
}

/// Premiere image : empreinte de la luminance, en memoire (logiciel) ou par recopie GPU vers CPU (materiel).
fn first_frame_hash(
    sample: &IMFSample,
    w: usize,
    h: usize,
    gpu: Option<(&ID3D11Device, &ID3D11DeviceContext)>,
) -> windows::core::Result<(u64, bool)> {
    // SAFETY : COM ; les tampons verrouilles ne sont lus qu'entre verrouillage et deverrouillage.
    unsafe {
        let buffer = sample.GetBufferByIndex(0)?;
        if let (Ok(dxgi), Some((dev, ctx))) = (buffer.cast::<IMFDXGIBuffer>(), gpu) {
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let src = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut desc);
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                ArraySize: 1,
                ..desc
            };
            let mut staging = None;
            dev.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
            let staging = staging.ok_or(windows::core::Error::empty())?;
            ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &src, dxgi.GetSubresourceIndex()?, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let hash = luma_hash(m.pData as *const u8, m.RowPitch as usize, w, h);
            ctx.Unmap(&staging, 0);
            return Ok((hash, true));
        }
        let plane: IMF2DBuffer = buffer.cast()?;
        let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
        plane.Lock2D(&mut p, &mut pitch)?;
        let hash = luma_hash(p, pitch as usize, w, h);
        plane.Unlock2D()?;
        Ok((hash, false))
    }
}

fn decoder_info(reader: &IMFSourceReader) -> String {
    let get = || -> windows::core::Result<String> {
        // SAFETY : COM ; tampons locaux dimensionnes.
        unsafe {
            let ex: IMFSourceReaderEx = reader.cast()?;
            let mut mft = None;
            ex.GetTransformForStream(FIRST_VIDEO, 0, None, &mut mft)?;
            let a = mft.ok_or(windows::core::Error::empty())?.GetAttributes()?;
            let mut buf = [0u16; 128];
            let mut n = 0u32;
            let name = if a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut n)).is_ok() {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                format!("CLSID {:?}", a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).unwrap_or_default())
            };
            let aware = a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 1;
            Ok(format!("{name} (D3D11 aware: {aware})"))
        }
    };
    get().unwrap_or_else(|e| format!("inconnue ({e})"))
}

/// `child --mode handle|path [--hw 0|1] [--seeks N] [--reopen] [--hint]` ; la poignee (ou le chemin) arrive sur stdin.
pub fn run(args: &[String]) -> Res<()> {
    let mode = opt(args, "--mode").ok_or("--mode")?;
    let hardware = opt(args, "--hw").unwrap_or("1") == "1";
    let seeks: u32 = opt(args, "--seeks").unwrap_or("0").parse()?;
    let reopen_each_seek = flag(args, "--reopen");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let value = line.trim().to_string();
    say("mode", mode);
    say("handles_start", handle_count());
    say("is_appcontainer", is_appcontainer());
    if let Some(p) = opt(args, "--probe") {
        // Demonstration seulement : un chemin est donne au fils pour verifier qu il ne peut pas l ouvrir.
        say(
            "probe_open_by_path",
            std::fs::File::open(p).map_or_else(|e| format!("refuse ({e})"), |_| "AUTORISE".into()),
        );
    }

    let file = if mode == "handle" {
        let file = handle_stream::adopt(&value)?;
        // Moindre privilege : la poignee doit refuser l'ecriture (critere C14).
        // SAFETY : poignee valide ; un octet depuis une constante locale ; l'ecriture doit echouer.
        let write = unsafe { WriteFile(file.raw(), Some(&[0u8]), None, None) };
        say("write_denied", write.is_err_and(|e| e.code() == ERROR_ACCESS_DENIED.to_hresult()));
        Some(file)
    } else {
        None
    };

    // SAFETY (tout le bloc) : COM, D3D11 et Media Foundation ; chaque objet vit plus longtemps que ses emprunts.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.ok_or("attributs")?;
        let mut gpu = None;
        if hardware {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let (dev, ctx) = (dev.ok_or("device")?, ctx.ok_or("contexte")?);
            let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut mgr) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.ok_or("gestionnaire")?;
            mgr.ResetDevice(&dev, token)?;
            attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &mgr)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            gpu = Some((dev, ctx));
        }
        let source = Source {
            file: file.clone(),
            path: if mode == "path" { value.clone() } else { String::new() },
            hint: flag(args, "--hint"),
            attrs: attrs.cast()?,
        };

        let t0 = Instant::now();
        let mut reader = source.open()?;
        say("open_ms", format!("{:.1}", t0.elapsed().as_secs_f64() * 1000.0));
        let ty = reader.GetCurrentMediaType(FIRST_VIDEO)?;
        let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        say("size", format!("{w}x{h}"));
        say("decoder", decoder_info(&reader));
        let (first_ts, first) = next_sample(&reader)?.ok_or("aucune image")?;
        let (hash, on_gpu) = first_frame_hash(&first, w, h, gpu.as_ref().map(|(d, c)| (d, c)))?;
        say("first_ts_100ns", first_ts);
        say("first_hash", format!("{hash:016x}"));
        say("first_frame_in_gpu_texture", on_gpu);

        // Decodage complet : nombre d'images et derniere date.
        seek(&reader, 0)?;
        let (mut frames, mut last_ts) = (0u64, 0i64);
        while let Some((ts, _)) = next_sample(&reader)? {
            frames += 1;
            last_ts = ts;
        }
        say("frames", frames);
        say("last_ts_100ns", last_ts);

        // Seeks : positions repetees 0, 1/2, 3/4 de la duree ; 3 d'echauffement hors mesure.
        let span_us = last_ts / 10;
        let seek_once = |i: u32, reader: &mut IMFSourceReader| -> windows::core::Result<i64> {
            let target = [0, span_us / 2, span_us * 3 / 4][(i % 3) as usize];
            if reopen_each_seek {
                *reader = source.open()?;
            }
            seek(reader, target)?;
            let (ts, _) = next_sample(reader)?.ok_or(windows::core::Error::empty())?;
            Ok(ts - target * 10)
        };
        for i in 0..3 {
            seek_once(i, &mut reader)?;
        }
        let (mem0, handles0, t1) = (private_mb(), handle_count(), Instant::now());
        let mut worst = 0i64;
        let mut offsets = Vec::new();
        for i in 0..seeks {
            let off = seek_once(i, &mut reader)?;
            worst = worst.max(off.abs());
            offsets.push(off);
        }
        if seeks > 0 {
            let (mem1, ms) = (private_mb(), t1.elapsed().as_secs_f64() * 1000.0 / f64::from(seeks));
            say("seeks", seeks);
            say("reopen_each_seek", reopen_each_seek);
            say("seek_ms_avg", format!("{ms:.1}"));
            say("private_mb_before", format!("{mem0:.1}"));
            say("private_mb_after", format!("{mem1:.1}"));
            say("private_mb_per_seek", format!("{:.2}", (mem1 - mem0) / f64::from(seeks)));
            say("handles_growth", i64::from(handle_count()) - i64::from(handles0));
            say("seek_worst_offset_ms", worst / 10_000);
            let sum: i64 = offsets.iter().sum();
            say("seek_offsets_sum_100ns", sum);
        }
        drop(reader);
        drop(source);
        MFShutdown()?;
        say("live_streams_at_end", handle_stream::live_streams());
    }
    say("done", 1);
    Ok(())
}
